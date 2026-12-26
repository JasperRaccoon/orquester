//! Port of packages/api/src/workflows/patch.ts
//!
//! Automated workflows: patch operations (spec §8.2) and the create request's materialisation.
//!
//! [`apply_workflow_patch`] applies ops IN ORDER to a copy and fails with a [`WorkflowPatchError`] naming the first op that cannot
//! apply; the caller then keeps the original (the batch is atomic). It checks what one op can break (references, handles, schemas of
//! touched blocks) but not the whole workflow: the daemon runs `validate_workflow` on the result before saving.
//!
//! In this port the ops and the create request are the JSON the client sent, not `WorkflowPatchOp` / `CreateWorkflowRequest`:
//! a malformed op is refused here with a message naming what is wrong with it. A caller holding the typed form passes
//! `rt::json::to_value(&request)`.
use std::borrow::Cow;
use std::rc::Rc;

use orq_api_workflows_2::api_pkg::workflows::types::{Workflow, WorkflowNode};
use rt::ErrorClass;
use rt::date::Date;
use rt::json::{Map, Value};

/// An op (or an item of a create request) that cannot apply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowPatchError {
    /// 0-based index of the op that failed (for a create: nodes first, then edges).
    pub op_index: usize,
    pub message: String,
}
impl WorkflowPatchError {
    /// `new WorkflowPatchError(opIndex, message)`.
    pub fn new(op_index: usize, message: impl Into<String>) -> Self {
        Self { op_index, message: message.into() }
    }
}
impl ErrorClass for WorkflowPatchError {
    fn name(&self) -> Cow<'static, str> {
        "WorkflowPatchError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
    fn props(&self) -> Map<String, Value> {
        [("opIndex".to_owned(), Value::from(self.op_index))].into_iter().collect()
    }
}

/// What a patch takes from outside.
#[derive(Clone)]
pub struct PatchEnvironment {
    pub mint_id: Rc<dyn Fn() -> String>,
    /// The clock `updated_at` / `created_at` read.
    pub now: Rc<dyn Fn() -> Date>,
}
impl PatchEnvironment {
    /// `{ mintId, now: () => … }`.
    pub fn new(mint_id: impl Fn() -> String + 'static, now: impl Fn() -> Date + 'static) -> Self {
        Self { mint_id: Rc::new(mint_id), now: Rc::new(now) }
    }
    /// `{ mintId, now: <a fixed date> }`.
    pub fn at(mint_id: impl Fn() -> String + 'static, now: Date) -> Self {
        Self::new(mint_id, move || now)
    }
}

/// Resolve a node reference: an id first, then a name.
pub fn find_workflow_node<'a>(workflow: &'a Workflow, node_ref: &str) -> Option<&'a WorkflowNode> {
    let nodes = &workflow.nodes;
    nodes.iter().find(|node| node.id == node_ref).or_else(|| nodes.iter().find(|node| node.name == node_ref))
}

/// Apply `ops` (a list of `WorkflowPatchOp`, as sent) in order to a copy of `workflow` and return it with `updated_at` stamped (the
/// revision is the daemon's). Fails with a [`WorkflowPatchError`] naming the first op that cannot apply.
pub fn apply_workflow_patch(workflow: &Workflow, ops: &Value, env: &PatchEnvironment) -> rt::Result<Workflow> {
    todo!()
}

/// The workflow a `POST /api/workflows` creates from `request` (a `CreateWorkflowRequest`, as sent): a fresh id, revision 0,
/// timestamps, settings and block defaults, minted names, and positions for blocks that lack them (all of them when `autoLayout`).
/// Edges name blocks by id or name. Fails with a [`WorkflowPatchError`] (its `op_index` counts the request's nodes, then its
/// edges).
pub fn create_workflow_from_request(request: &Value, env: &PatchEnvironment) -> rt::Result<Workflow> {
    todo!()
}
