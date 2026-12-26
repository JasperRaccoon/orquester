//! Port of apps/daemon/src/workflows/nodes/shell.ts
//!
//! The Shell block (spec §4, §5.6). The script is NEVER rendered: values reach it only through `env`, whose values are templates
//! (secrets allowed). Exit 0 = success. The output is `{stdout, stderr, exitCode}`: each stream's tail within half the output cap,
//! redacted.
use async_trait::async_trait;
use orq_api_5::api_pkg::WorkflowNodeType;
use orq_workflows_1::workflows::contracts::{NodeExecutionContext, NodeExecutor, NodeResult};
use rt::Result;
use std::rc::Rc;

/// `createShellExecutor`'s object.
struct ShellExecutor;

#[async_trait(?Send)]
impl NodeExecutor for ShellExecutor {
    fn node_type(&self) -> WorkflowNodeType {
        WorkflowNodeType::Shell
    }
    async fn execute(&self, ctx: Rc<NodeExecutionContext>) -> Result<NodeResult> {
        todo!()
    }
}

/// The executor of the Shell block.
pub fn create_shell_executor() -> Rc<dyn NodeExecutor> {
    Rc::new(ShellExecutor)
}
