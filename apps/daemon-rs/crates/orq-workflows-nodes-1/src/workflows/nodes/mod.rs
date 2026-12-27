//! Port of apps/daemon/src/workflows/nodes/index.ts
//!
//! Every block executor but the agent's (which the agent module provides).
pub mod code;
pub mod flow;
pub mod gate;
pub mod regex_worker;
pub mod shell;
pub mod subworkflow;
pub mod wait;

use self::code::create_code_executor;
use self::flow::{create_if_executor, create_merge_executor, create_stop_executor, create_switch_executor, create_trigger_executors};
use self::gate::{GateExecutorOptions, create_gate_executor};
use self::shell::create_shell_executor;
use self::subworkflow::create_sub_workflow_executor;
use self::wait::create_wait_executor;
use orq_api_5::api_pkg::WorkflowNodeType;
use orq_root_3::workflows::nodes::http::create_http_executor;
use orq_workflows_1::workflows::contracts::{NodeExecutor, NodeExecutorRegistry};
use std::rc::Rc;

/// [`create_node_executors`]'s options.
#[derive(Clone, Default)]
pub struct NodeExecutorsOptions {
    /// The agent block's executor (`agent/*`); without it an agent block fails "no executor".
    pub agent: Option<Rc<dyn NodeExecutor>>,
}

/// The executor of every block type, the agent's only when it is given.
pub fn create_node_executors(options: NodeExecutorsOptions) -> NodeExecutorRegistry {
    let [manual, schedule, git] = create_trigger_executors();
    let executors = [
        manual,
        schedule,
        git,
        create_code_executor(),
        create_shell_executor(),
        create_http_executor(),
        create_if_executor(),
        create_switch_executor(),
        create_merge_executor(),
        create_stop_executor(),
        create_wait_executor(),
        // The reviewer agent decider runs on the agent block's executor.
        create_gate_executor(GateExecutorOptions { agent: options.agent.clone() }),
        create_sub_workflow_executor(),
    ];
    let mut registry: NodeExecutorRegistry = executors.into_iter().map(|executor| (executor.node_type(), executor)).collect();
    if let Some(agent) = options.agent {
        registry.insert(WorkflowNodeType::Agent, agent);
    }
    registry
}
