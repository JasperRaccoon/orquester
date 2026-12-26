//! Port of apps/daemon/src/workflows/nodes/shell.ts
//!
//! The Shell block (spec §4, §5.6). The script is NEVER rendered: values reach it only through `env`, whose values are templates
//! (secrets allowed). Exit 0 = success. The output is `{stdout, stderr, exitCode}`: each stream's tail within half the output cap,
//! redacted.
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_api_5::api_pkg::{WORKFLOW_LIMITS, WorkflowBlockError, WorkflowBlockErrorKind, WorkflowNodeType};
use orq_config_3::config_pkg::ShellBlockConfig;
use orq_root_3::workflows::nodes::process::{ProcessOutcome, Spawnable, describe_duration, run_sandbox_attempt};
use orq_root_3::workflows::sandbox::log_reader::{LogRedactor, ReadLogWindowOptions, read_log_window};
use orq_root_3::workflows::sandbox::redact::create_redactor;
use orq_workflows_1::workflows::contracts::{NodeExecutionContext, NodeExecutor, NodeResult, SandboxKind, WaitingOn};
use orq_workflows_2::workflows::run_context::tail_utf8;
use rt::json::{self, Value};
use rt::{Result, path};
use serde_json::json;
use std::rc::Rc;

const MAX_OUTPUT_BYTES: usize = WORKFLOW_LIMITS.max_output_bytes;
/// Half the cap per stream, less room for the JSON around them (spec §3.2).
const TAIL_BYTES: usize = {
    let half = (MAX_OUTPUT_BYTES / 2).saturating_sub(4096);
    if half > 1024 { half } else { 1024 }
};

async fn file_size(path: &str) -> i64 {
    rt::fs::stat(path).await.map_or(0, |stat| stat.size as i64)
}

#[derive(Clone)]
struct Tail {
    text: String,
    cut: bool,
}

/// The redacted tail of a log within `max_bytes`, and whether it was cut.
async fn read_tail(path: String, max_bytes: i64, secrets: Rc<IndexMap<String, String>>) -> Result<Tail> {
    let size = file_size(&path).await;
    if size == 0 {
        return Ok(Tail { text: String::new(), cut: false });
    }
    let redactor = LogRedactor::from(create_redactor(&secrets));
    let from = (size - max_bytes).max(0);
    let window = read_log_window(&path, from, Some(max_bytes), Some(&redactor), ReadLogWindowOptions::default()).await?;
    Ok(Tail { text: window.text, cut: from > 0 })
}

/// The block's output and its warnings.
async fn collect(ctx: &NodeExecutionContext, attempt_dir: &str, exit_code: Option<i64>) -> Result<(Value, Vec<String>)> {
    let tail = |log: &str| read_tail(path::join(&[attempt_dir, log]), TAIL_BYTES as i64, ctx.secrets.clone());
    let mut tails = rt::promise::all([tail("stdout.log"), tail("stderr.log")]).await?.into_iter();
    let mut next = || tails.next().unwrap_or(Tail { text: String::new(), cut: false });
    let (mut stdout, mut stderr) = (next(), next());
    let output = |stdout: &Tail, stderr: &Tail| json!({ "stdout": stdout.text, "stderr": stderr.text, "exitCode": exit_code });
    // JSON escaping can grow a text past the cap (control characters): cut further until it fits.
    let mut budget = TAIL_BYTES;
    while budget > 1024 {
        if json::stringify(&output(&stdout, &stderr)).len() <= MAX_OUTPUT_BYTES {
            break;
        }
        for stream in [&mut stdout, &mut stderr] {
            *stream = Tail { text: tail_utf8(&stream.text, budget / 2), cut: true };
        }
        budget /= 2;
    }
    let mut warnings = Vec::new();
    if stdout.cut {
        warnings.push("stdout was cut to its tail; the whole log is kept.".to_owned());
    }
    if stderr.cut {
        warnings.push("stderr was cut to its tail; the whole log is kept.".to_owned());
    }
    Ok((output(&stdout, &stderr), warnings))
}

fn failed(kind: WorkflowBlockErrorKind, message: impl Into<String>, output: Option<Value>) -> Result<NodeResult> {
    Ok(NodeResult::Failed { error: WorkflowBlockError::new(kind, message), output })
}

/// `createShellExecutor`'s object.
struct ShellExecutor;

#[async_trait(?Send)]
impl NodeExecutor for ShellExecutor {
    fn node_type(&self) -> WorkflowNodeType {
        WorkflowNodeType::Shell
    }
    async fn execute(&self, ctx: Rc<NodeExecutionContext>) -> Result<NodeResult> {
        use WorkflowBlockErrorKind::{ExitCode, Expression, Internal, Interrupted, Timeout, Validation};
        let config = ctx.config::<ShellBlockConfig>()?;
        let mut env = IndexMap::new();
        let resumed = if let Some(WaitingOn::Process(wait)) = &ctx.resume_from { Some(wait) } else { None };
        if resumed.is_none() {
            for entry in &config.env {
                if !rt::re!(r"^[A-Za-z_][A-Za-z0-9_]*$").test(&entry.name) {
                    return failed(Validation, format!("\"{}\" is not a valid environment variable name.", entry.name), None);
                }
                let rendered = ctx.render(&entry.value).text;
                if rendered.contains('\0') {
                    return failed(Expression, format!("The value of {} contains a NUL byte.", entry.name), None);
                }
                env.insert(entry.name.clone(), rendered);
            }
        }
        let attempt_dir = match resumed {
            Some(wait) => wait.attempt_dir.clone(),
            None => ctx.attempt_dir().await?,
        };
        let spawn = Spawnable {
            kind: SandboxKind::Shell,
            source: config.script.clone(),
            shell: Some(config.shell),
            cwd: ctx.project.path.clone(),
            env,
            input: None,
            memory_mb: None,
            project_path: ctx.project.path.clone(),
        };
        let outcome = run_sandbox_attempt(&ctx, spawn).await?;
        if let ProcessOutcome::SpawnFailed { message } = outcome {
            return failed(Internal, format!("The shell block could not start: {message}"), None);
        }
        if ctx.signal.aborted() {
            return Ok(NodeResult::Cancelled);
        }
        let ProcessOutcome::Exit { exit } = outcome else {
            let (output, _) = collect(&ctx, &attempt_dir, None).await?;
            return failed(Interrupted, "The shell block's process ended without recording its exit.", Some(output));
        };
        let (output, warnings) = collect(&ctx, &attempt_dir, exit.code).await?;
        // The run did not cancel it (checked above): a runner stopped from outside is a failure.
        if exit.cancelled == Some(true) {
            return failed(Interrupted, "The script was stopped from outside the workflow.", Some(output));
        }
        if exit.timed_out {
            return failed(Timeout, format!("The shell block ran past its {} timeout.", describe_duration(ctx.timeout_ms)), Some(output));
        }
        if let Some(error) = exit.error {
            return failed(Internal, error, Some(output));
        }
        match exit.code {
            Some(0) => Ok(NodeResult::Succeeded { output: Some(output), handle: None, warnings: (!warnings.is_empty()).then_some(warnings) }),
            Some(code) => failed(ExitCode, format!("The script exited with code {code}."), Some(output)),
            None => {
                let signal = exit.signal.filter(|signal| !signal.is_empty()).map(|signal| format!(" ({signal})")).unwrap_or_default();
                failed(Interrupted, format!("The script was killed{signal}."), Some(output))
            }
        }
    }
}

/// The executor of the Shell block.
pub fn create_shell_executor() -> Rc<dyn NodeExecutor> {
    Rc::new(ShellExecutor)
}
