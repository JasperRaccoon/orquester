//! Port of apps/daemon/src/workflows/nodes/code.ts
//!
//! The Code block: the user's JavaScript module in the sandbox (spec §4, §5.6). input.json = the expression context + the resolved
//! secrets; `stop()` ends the run as stopped; a throw fails the block with its message and stack.
use async_trait::async_trait;
use orq_api_5::api_pkg::WorkflowNodeType;
use orq_workflows_1::workflows::contracts::{NodeExecutionContext, NodeExecutor, NodeResult};
use rt::Result;
use std::rc::Rc;

/// `createCodeExecutor`'s object.
struct CodeExecutor;

#[async_trait(?Send)]
impl NodeExecutor for CodeExecutor {
    fn node_type(&self) -> WorkflowNodeType {
        WorkflowNodeType::Code
    }
    async fn execute(&self, ctx: Rc<NodeExecutionContext>) -> Result<NodeResult> {
        todo!()
    }
}

/// The executor of the Code block.
pub fn create_code_executor() -> Rc<dyn NodeExecutor> {
    Rc::new(CodeExecutor)
}
