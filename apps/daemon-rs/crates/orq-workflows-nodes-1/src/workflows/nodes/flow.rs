//! Port of apps/daemon/src/workflows/nodes/flow.ts
//!
//! The flow blocks: IF, Switch, Merge, Stop, and the triggers (spec §3.2, §4). They read the run context and choose a handle; a
//! `matches` rule runs in a worker (`regex_worker.rs`).
use async_trait::async_trait;
use orq_api_5::api_pkg::WorkflowNodeType;
use orq_workflows_1::workflows::contracts::{NodeExecutionContext, NodeExecutor, NodeResult};
use rt::Result;
use std::rc::Rc;

/// `createTriggerExecutors`'s objects: a trigger's output is the event that fired the run (§6).
struct TriggerExecutor(WorkflowNodeType);

#[async_trait(?Send)]
impl NodeExecutor for TriggerExecutor {
    fn node_type(&self) -> WorkflowNodeType {
        self.0
    }
    async fn execute(&self, ctx: Rc<NodeExecutionContext>) -> Result<NodeResult> {
        todo!()
    }
}

/// The executors of the manual, schedule and git triggers, in that order.
pub fn create_trigger_executors() -> [Rc<dyn NodeExecutor>; 3] {
    [WorkflowNodeType::TriggerManual, WorkflowNodeType::TriggerSchedule, WorkflowNodeType::TriggerGit]
        .map(|r#type| Rc::new(TriggerExecutor(r#type)) as Rc<dyn NodeExecutor>)
}

/// `createIfExecutor`'s object.
struct IfExecutor;

#[async_trait(?Send)]
impl NodeExecutor for IfExecutor {
    fn node_type(&self) -> WorkflowNodeType {
        WorkflowNodeType::If
    }
    async fn execute(&self, ctx: Rc<NodeExecutionContext>) -> Result<NodeResult> {
        todo!()
    }
}

/// The executor of the IF block.
pub fn create_if_executor() -> Rc<dyn NodeExecutor> {
    Rc::new(IfExecutor)
}

/// `createSwitchExecutor`'s object.
struct SwitchExecutor;

#[async_trait(?Send)]
impl NodeExecutor for SwitchExecutor {
    fn node_type(&self) -> WorkflowNodeType {
        WorkflowNodeType::Switch
    }
    async fn execute(&self, ctx: Rc<NodeExecutionContext>) -> Result<NodeResult> {
        todo!()
    }
}

/// The executor of the Switch block.
pub fn create_switch_executor() -> Rc<dyn NodeExecutor> {
    Rc::new(SwitchExecutor)
}

/// `createMergeExecutor`'s object.
struct MergeExecutor;

#[async_trait(?Send)]
impl NodeExecutor for MergeExecutor {
    fn node_type(&self) -> WorkflowNodeType {
        WorkflowNodeType::Merge
    }
    async fn execute(&self, ctx: Rc<NodeExecutionContext>) -> Result<NodeResult> {
        todo!()
    }
}

/// `{[nodeName]: output}` of every branch that arrived ("first" mode runs on the first arrival).
pub fn create_merge_executor() -> Rc<dyn NodeExecutor> {
    Rc::new(MergeExecutor)
}

/// `createStopExecutor`'s object.
struct StopExecutor;

#[async_trait(?Send)]
impl NodeExecutor for StopExecutor {
    fn node_type(&self) -> WorkflowNodeType {
        WorkflowNodeType::Stop
    }
    async fn execute(&self, ctx: Rc<NodeExecutionContext>) -> Result<NodeResult> {
        todo!()
    }
}

/// Ends the run; its rendered value becomes the run's final output.
pub fn create_stop_executor() -> Rc<dyn NodeExecutor> {
    Rc::new(StopExecutor)
}
