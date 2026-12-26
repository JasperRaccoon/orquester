//! Port of apps/daemon/src/workflows/nodes/wait.ts
//!
//! The Wait block (spec §4): a duration, or the next HH:MM in a time zone; at most 7 days. Resumable through the `timer` `WaitingOn`:
//! a restart re-arms at the same wall-clock instant. The output is the input, passed through.
use async_trait::async_trait;
use orq_api_5::api_pkg::WorkflowNodeType;
use orq_workflows_1::workflows::contracts::{NodeExecutionContext, NodeExecutor, NodeResult};
use rt::Result;
use std::rc::Rc;

/// `createWaitExecutor`'s object.
struct WaitExecutor;

#[async_trait(?Send)]
impl NodeExecutor for WaitExecutor {
    fn node_type(&self) -> WorkflowNodeType {
        WorkflowNodeType::Wait
    }
    async fn execute(&self, ctx: Rc<NodeExecutionContext>) -> Result<NodeResult> {
        todo!()
    }
}

/// The executor of the Wait block.
pub fn create_wait_executor() -> Rc<dyn NodeExecutor> {
    Rc::new(WaitExecutor)
}
