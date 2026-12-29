//! Port of apps/daemon/src/workflows/nodes/subworkflow.ts
//!
//! The Run workflow block: a child run of another workflow, linked both ways, depth ≤ 5, cycles refused. Its output is the
//! child's final output; a child that does not succeed fails the block with `child_run_failed`. Resumable through the `child-run`
//! `WaitingOn`.
use async_trait::async_trait;
use orq_api_5::api_pkg::{
    ExpressionRoot, PromptLiveInput, PromptTrustInput, WorkflowBlockError, WorkflowBlockErrorKind, WorkflowErrorCode, WorkflowNodeType,
    WorkflowRunStatus, create_prompt_trust, template_references,
};
use orq_config_3::config_pkg::SubWorkflowConfig;
use orq_root_3::workflows::nodes::process::describe_duration;
use orq_workflows_1::workflows::contracts::{ChildRunWait, NodeExecutionContext, NodeExecutor, NodeResult, NodeRunPatch, RunChildRequest, WaitingOn};
use orq_workflows_2::workflows::run_context::{ChildRunUnknownError, EngineStoppedError, WorkflowEngineError, filtered_secret_texts};
use rt::abort::{AbortController, AbortSignal};
use rt::json::{self, Map, Value};
use rt::{Error, Result, date, num, str16};
use serde_json::json;
use std::cell::Cell;
use std::rc::Rc;

/// Why `run_child` failed, as the block's result; an engine that is stopping is an error.
fn not_started(error: Error) -> Result<NodeResult> {
    let engine = error.downcast_ref::<WorkflowEngineError>();
    // The engine is stopping: no child started, and none may: the block resumes (and starts its child) after the restart; never a
    // validation failure.
    if engine.is_some_and(|refusal| refusal.code == WorkflowErrorCode::EngineUnavailable) {
        return Err(EngineStoppedError.into());
    }
    let failed = |kind, detail| {
        let message = error.message().to_owned();
        Ok(NodeResult::failed(WorkflowBlockError { detail, ..WorkflowBlockError::new(kind, message) }))
    };
    // Only a definition the child cannot run is a validation failure: not knowing whether this attempt's child exists (or one being
    // started) is an interruption, never retried.
    if error.is::<ChildRunUnknownError>() {
        return failed(WorkflowBlockErrorKind::Interrupted, Some(json!({ "childRunUnknown": true })));
    }
    let limit = engine.is_some_and(|refusal| refusal.code == WorkflowErrorCode::LimitExceeded);
    let kind = if limit { WorkflowBlockErrorKind::LimitExceeded } else { WorkflowBlockErrorKind::Validation };
    // The child's declared inputs refused the value: every problem, field by field.
    let input_errors = engine.and_then(|refusal| refusal.input_errors.as_ref());
    failed(kind, input_errors.map(|errors| json!({ "inputErrors": json::to_value(errors) })))
}

/// The `try` block of `execute`.
async fn run(ctx: &NodeExecutionContext, signal: AbortSignal, timed_out: &Cell<bool>) -> Result<NodeResult> {
    let named = |run_id: &str| NodeRunPatch { child_run_id: Some(run_id.to_owned()), ..NodeRunPatch::default() };
    let result = if let Some(WaitingOn::ChildRun(wait)) = &ctx.resume_from {
        ctx.update(named(&wait.run_id));
        (ctx.services.await_run)(wait.run_id.clone(), signal).await?
    } else {
        let config = ctx.config::<SubWorkflowConfig>()?;
        let template = config.input.as_deref().filter(|input| !str16::trim(input).is_empty());
        let input = match template {
            Some(template) => ctx.render_value(template).value,
            None => ctx.expression_context().input,
        };
        let untrusted = passes_untrusted(ctx, template);
        let request = RunChildRequest {
            workflow_id: config.workflow_id.clone(),
            input: input.unwrap_or(Value::Null),
            parent_run_id: ctx.run_id.clone(),
            parent_node_id: ctx.node.id.clone(),
            depth: ctx.depth,
            signal,
            // One child per attempt: asking again (a resumed attempt) returns the same run.
            attempt: Some(ctx.attempt),
            untrusted: untrusted.then_some(true),
            secret_texts: template.map(|template| filtered_secret_texts(template, &ctx.secrets)).unwrap_or_default(),
        };
        let started = match (ctx.services.run_child)(request).await {
            Ok(started) => started,
            Err(error) => return not_started(error),
        };
        ctx.set_waiting_on(Some(ChildRunWait { run_id: started.run_id.clone(), extra: Map::new() }.into())).await?;
        ctx.update(named(&started.run_id));
        started.wait.await?
    };
    ctx.set_waiting_on(None).await?;
    if matches!(result.status, WorkflowRunStatus::Succeeded | WorkflowRunStatus::Stopped) {
        return Ok(NodeResult::succeeded(result.final_output.unwrap_or(Value::Null)));
    }
    if timed_out.get() {
        let message = format!("The sub-workflow did not finish within {}.", describe_duration(ctx.timeout_ms));
        return Ok(NodeResult::failed(WorkflowBlockError::new(WorkflowBlockErrorKind::Timeout, message)));
    }
    if ctx.signal.aborted() {
        return Ok(NodeResult::Cancelled);
    }
    let status = result.status;
    let reason = json::non_empty(result.error.as_deref()).map_or_else(|| ".".to_owned(), |error| format!(": {error}"));
    let message = format!("The sub-workflow \"{}\" {status}{reason}", result.workflow_name);
    let detail = Some(json!({ "runId": result.id, "status": status }));
    let error = WorkflowBlockError { detail, ..WorkflowBlockError::new(WorkflowBlockErrorKind::ChildRunFailed, message) };
    Ok(NodeResult::Failed { error, output: result.final_output })
}

/// Whether the child's input may carry text someone else wrote (`prompt_safety.rs`): its template reads untrusted data, or (no
/// template) the block's own input is. The child then frames it in its agent prompts.
fn passes_untrusted(ctx: &NodeExecutionContext, template: Option<&str>) -> bool {
    let trigger = ctx.expression_context().trigger.unwrap_or(Value::Null);
    let live_inputs = ctx.live_inputs().into_iter().map(|input| PromptLiveInput { node_id: input.node_id, name: input.name }).collect();
    let trust = create_prompt_trust(PromptTrustInput { workflow: &ctx.workflow, node_id: &ctx.node.id, trigger: &trigger, live_inputs });
    match template {
        None => trust(ExpressionRoot::Input, &[]),
        Some(template) => template_references(template).iter().any(|reference| trust(reference.root, &reference.path)),
    }
}

/// `createSubWorkflowExecutor`'s object.
struct SubWorkflowExecutor;

#[async_trait(?Send)]
impl NodeExecutor for SubWorkflowExecutor {
    fn node_type(&self) -> WorkflowNodeType {
        WorkflowNodeType::Workflow
    }
    async fn execute(&self, ctx: Rc<NodeExecutionContext>) -> Result<NodeResult> {
        let clock = &ctx.services.clock;
        let controller = AbortController::new();
        let aborter = controller.clone();
        let on_abort = ctx.signal.on_abort(move |_| aborter.abort());
        if ctx.signal.aborted() {
            controller.abort();
        }
        let timed_out = Rc::new(Cell::new(false));
        let timer = ctx.timeout_ms.is_finite().then(|| {
            let started_at = ctx.started_at.as_deref().map_or_else(|| clock.now().get_time(), date::parse);
            let left = started_at + ctx.timeout_ms - clock.now().get_time();
            let (controller, timed_out) = (controller.clone(), timed_out.clone());
            let expire = move || {
                timed_out.set(true);
                controller.abort();
            };
            clock.set_timeout(Box::new(expire), num::max(0.0, left) as i64)
        });
        let result = run(&ctx, controller.signal(), &timed_out).await;
        if let Some(timer) = timer {
            timer.cancel();
        }
        ctx.signal.off(on_abort);
        result
    }
}

/// The executor of the Run workflow block.
pub fn create_sub_workflow_executor() -> Rc<dyn NodeExecutor> {
    Rc::new(SubWorkflowExecutor)
}
