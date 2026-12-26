//! Port of apps/daemon/src/workflows/nodes/flow.ts
//!
//! The flow blocks: IF, Switch, Merge, Stop, and the triggers (spec §3.2, §4). They read the run context and choose a handle; a
//! `matches` rule runs in a worker (`regex_worker.rs`).
use async_trait::async_trait;
use super::regex_worker::shared_regex_matcher;
use orq_api_5::api_pkg::{ExpressionContext, SwitchConfigLike, WorkflowNodeType, evaluate_rules_async, evaluate_switch_async};
use orq_config_3::config_pkg::{IfConfig, StopConfig, SwitchConfig};
use orq_workflows_1::workflows::contracts::{NodeExecutionContext, NodeExecutor, NodeResult};
use rt::json::{self, Map, Value};
use rt::{Result, str16};
use std::rc::Rc;

fn rule_context(ctx: &NodeExecutionContext) -> ExpressionContext {
    ExpressionContext { secrets: (*ctx.secrets).clone(), ..ctx.expression_context() }
}

/// A template that is set and not blank.
fn written(template: &Option<String>) -> Option<&str> {
    template.as_deref().filter(|text| !str16::trim(text).is_empty())
}

/// `createTriggerExecutors`'s objects: a trigger's output is the event that fired the run (§6).
struct TriggerExecutor(WorkflowNodeType);

#[async_trait(?Send)]
impl NodeExecutor for TriggerExecutor {
    fn node_type(&self) -> WorkflowNodeType {
        self.0
    }
    async fn execute(&self, ctx: Rc<NodeExecutionContext>) -> Result<NodeResult> {
        Ok(NodeResult::succeeded(ctx.expression_context().trigger.unwrap_or(Value::Null)))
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
        let config = ctx.config::<IfConfig>()?;
        let context = rule_context(&ctx);
        // `matches` runs in a worker with a hard timeout, never on this loop.
        let evaluated = evaluate_rules_async(config.combine, &config.rules, &context, &shared_regex_matcher().matcher()).await;
        let handle = if evaluated.result { "true" } else { "false" };
        Ok(NodeResult::Succeeded {
            output: context.input,
            handle: Some(handle.to_owned()),
            warnings: Some(evaluated.warnings),
        })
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
        let config = SwitchConfigLike::from(ctx.config::<SwitchConfig>()?);
        let context = rule_context(&ctx);
        let evaluated = evaluate_switch_async(&config, &context, &shared_regex_matcher().matcher()).await;
        Ok(NodeResult::Succeeded {
            output: context.input,
            // No case and no fallback output: every outgoing edge is dead.
            handle: Some(evaluated.handle.unwrap_or_else(|| "none".to_owned())),
            warnings: Some(evaluated.warnings),
        })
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
        let mut output = Map::new();
        for input in ctx.live_inputs() {
            output.insert(input.name, input.output.unwrap_or(Value::Null));
        }
        json::order_keys(&mut output);
        Ok(NodeResult::succeeded(output))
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
        let config = ctx.config::<StopConfig>()?;
        let output = match written(&config.value) {
            Some(value) => ctx.render_value(value).value,
            None => ctx.expression_context().input,
        };
        let message = written(&config.message).map(|message| ctx.render(message).text);
        Ok(NodeResult::Stopped { r#as: config.r#as, message, output })
    }
}

/// Ends the run; its rendered value becomes the run's final output.
pub fn create_stop_executor() -> Rc<dyn NodeExecutor> {
    Rc::new(StopExecutor)
}
