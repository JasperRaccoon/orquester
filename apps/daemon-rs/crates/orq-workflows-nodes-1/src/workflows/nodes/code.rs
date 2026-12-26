//! Port of apps/daemon/src/workflows/nodes/code.ts
//!
//! The Code block: the user's JavaScript module in the sandbox (spec §4, §5.6). input.json = the expression context + the resolved
//! secrets; `stop()` ends the run as stopped; a throw fails the block with its message and stack.
use async_trait::async_trait;
use orq_api_5::api_pkg::{WorkflowBlockError, WorkflowBlockErrorKind, WorkflowNodeType};
use orq_config_3::config_pkg::{CodeBlockConfig, StopAs};
use orq_root_3::workflows::nodes::process::{ProcessOutcome, Spawnable, describe_duration, run_sandbox_attempt};
use orq_workflows_1::workflows::contracts::{NodeExecutionContext, NodeExecutor, NodeResult, SandboxKind, SandboxResult};
use rt::Result;
use rt::json::{self, Map, Value};
use serde_json::json;
use std::rc::Rc;

/// `{ ...ctx.expressionContext(), secrets: ctx.secrets }`, in the engine's key order; an `undefined` root is left out.
fn input(ctx: &NodeExecutionContext) -> Map<String, Value> {
    let context = ctx.expression_context();
    let mut nodes = json::to_value(&context.nodes);
    if let Some(nodes) = nodes.as_object_mut() {
        json::order_keys(nodes);
    }
    let roots = [
        ("input", context.input),
        ("nodes", Some(nodes)),
        ("trigger", context.trigger),
        ("run", context.run),
        ("project", context.project),
        ("workflow", context.workflow),
        ("loop", context.r#loop.map(|own| json::to_value(&own))),
        ("secrets", Some(json::to_value(&*ctx.secrets))),
    ];
    roots.into_iter().filter_map(|(root, value)| Some((root.to_owned(), value?))).collect()
}

fn failed(kind: WorkflowBlockErrorKind, message: impl Into<String>) -> Result<NodeResult> {
    Ok(NodeResult::failed(WorkflowBlockError::new(kind, message)))
}

/// `createCodeExecutor`'s object.
struct CodeExecutor;

#[async_trait(?Send)]
impl NodeExecutor for CodeExecutor {
    fn node_type(&self) -> WorkflowNodeType {
        WorkflowNodeType::Code
    }
    async fn execute(&self, ctx: Rc<NodeExecutionContext>) -> Result<NodeResult> {
        use WorkflowBlockErrorKind::{Exception, ExitCode, Internal, Interrupted, Timeout};
        let config = ctx.config::<CodeBlockConfig>()?;
        let spawn = Spawnable {
            kind: SandboxKind::Code,
            source: config.source.clone(),
            shell: None,
            cwd: ctx.project.path.clone(),
            env: Default::default(),
            input: Some(input(&ctx)),
            memory_mb: config.memory_mb,
            project_path: ctx.project.path.clone(),
        };
        let exit = match run_sandbox_attempt(&ctx, spawn).await? {
            ProcessOutcome::SpawnFailed { message } => return failed(Internal, format!("The code block could not start: {message}")),
            ProcessOutcome::Lost => return failed(Interrupted, "The code block's process ended without recording a result."),
            ProcessOutcome::Exit { exit } => exit,
        };
        // Cancelled only when the RUN asked for it; a runner stopped from outside (a SIGTERM nobody in the engine sent) is a failure, or
        // the run would read succeeded with this block skipped.
        if ctx.signal.aborted() {
            return Ok(NodeResult::Cancelled);
        }
        if exit.cancelled == Some(true) {
            return failed(Interrupted, "The code block's process was stopped from outside the workflow.");
        }
        if let Some(SandboxResult::Stop { reason }) = exit.result {
            return Ok(NodeResult::Stopped { r#as: StopAs::Success, message: reason, output: None });
        }
        if exit.timed_out {
            return failed(Timeout, format!("The code block ran past its {} timeout.", describe_duration(ctx.timeout_ms)));
        }
        match exit.result {
            Some(SandboxResult::Ok { value }) => return Ok(NodeResult::succeeded(value)),
            Some(SandboxResult::Error { message, stack }) => {
                let detail = stack.map(|stack| json!({ "stack": stack }));
                return Ok(NodeResult::failed(WorkflowBlockError { detail, ..WorkflowBlockError::new(Exception, message) }));
            }
            _ => {}
        }
        if let Some(error) = exit.error {
            return failed(Internal, error);
        }
        if exit.interrupted == Some(true) {
            return failed(Interrupted, "The code block's process was killed before it finished.");
        }
        if let Some(signal) = exit.signal {
            return failed(Interrupted, format!("The code block's process was killed ({signal}) — out of memory?"));
        }
        if let Some(code) = exit.code.filter(|code| *code != 0) {
            return failed(ExitCode, format!("The code block exited with code {code}."));
        }
        failed(Internal, "The code block ended without a result.")
    }
}

/// The executor of the Code block.
pub fn create_code_executor() -> Rc<dyn NodeExecutor> {
    Rc::new(CodeExecutor)
}
