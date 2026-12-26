//! Port of apps/daemon/src/workflows/nodes/gate.ts
//!
//! The Gate block (spec 2026-11-10 §6). It pauses the run for a decision between named choices; each choice is an output handle
//! `choice:<id>`.
//!
//! Opening renders the question and details, stores the gate's record (`PersistedRun.gates`, through the engine's gate host) and
//! persists `WaitingOn {kind: "gate"}` in the SAME save, before any push, launcher message or reviewer agent. The gate then waits in
//! phases (`gates/state.rs`): the agent phase (a reviewer agent, or the chat that launched the run) bounded by `decider.maxMinutes`;
//! then the person phase bounded by `timeout` from its start (else 7 days). Both deadlines are the record's, re-armed after a restart.
//! The person may decide in either phase; the first decision wins (the gate host persists it before this block finishes). Cancelling
//! the run cancels the gate and interrupts its reviewer agent. A gate wait holds no slot and is exempt from the 5-minute default
//! timeout.
use async_trait::async_trait;
use orq_api_5::api_pkg::WorkflowNodeType;
use orq_workflows_1::workflows::contracts::{NodeExecutionContext, NodeExecutor, NodeResult};
use rt::Result;
use std::rc::Rc;

/// [`create_gate_executor`]'s options.
#[derive(Clone, Default)]
pub struct GateExecutorOptions {
    /// The agent block's executor: the reviewer agent decider runs on it. Without it, a reviewer gate asks the person.
    pub agent: Option<Rc<dyn NodeExecutor>>,
}

/// `createGateExecutor`'s object.
struct GateExecutor {
    agent: Option<Rc<dyn NodeExecutor>>,
}

#[async_trait(?Send)]
impl NodeExecutor for GateExecutor {
    fn node_type(&self) -> WorkflowNodeType {
        WorkflowNodeType::Gate
    }
    async fn execute(&self, ctx: Rc<NodeExecutionContext>) -> Result<NodeResult> {
        todo!()
    }
}

/// The executor of the Gate block.
pub fn create_gate_executor(options: GateExecutorOptions) -> Rc<dyn NodeExecutor> {
    Rc::new(GateExecutor { agent: options.agent })
}
