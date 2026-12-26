//! Port of apps/daemon/src/workflows/nodes/subworkflow.ts
//!
//! The Run workflow block (spec §4): a child run of another workflow, linked both ways, depth ≤ 5, cycles refused. Its output is the
//! child's final output; a child that does not succeed fails the block with `child_run_failed`. Resumable through the `child-run`
//! `WaitingOn`.
use async_trait::async_trait;
use orq_api_5::api_pkg::WorkflowNodeType;
use orq_workflows_1::workflows::contracts::{NodeExecutionContext, NodeExecutor, NodeResult};
use rt::Result;
use std::rc::Rc;

/// `createSubWorkflowExecutor`'s object.
struct SubWorkflowExecutor;

#[async_trait(?Send)]
impl NodeExecutor for SubWorkflowExecutor {
    fn node_type(&self) -> WorkflowNodeType {
        WorkflowNodeType::Workflow
    }
    async fn execute(&self, ctx: Rc<NodeExecutionContext>) -> Result<NodeResult> {
        todo!()
    }
}

/// The executor of the Run workflow block.
pub fn create_sub_workflow_executor() -> Rc<dyn NodeExecutor> {
    Rc::new(SubWorkflowExecutor)
}
