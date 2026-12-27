//! Port of apps/daemon/src/workflows/nodes/process.ts
//!
//! Automated workflows, running one sandbox attempt for a code or shell block, resumable across a daemon restart through the
//! `process` WaitingOn (spec §5.6, §5.8).
use indexmap::IndexMap;
use orq_config_3::config_pkg::ShellKind;
use orq_api_5::api_pkg::WorkflowBlockLogs;
use orq_workflows_1::workflows::contracts::{NodeExecutionContext, NodeRunPatch, ProcessWait, SandboxExit, SandboxHandle, SandboxKind, SandboxSpawnRequest, SandboxWaitOptions,
    WaitingOn};
use rt::date::Date;
use rt::json::{Map, Value};
use rt::{Result, num};
use std::rc::Rc;

/// How an attempt's process ended.
#[derive(Clone, Debug, PartialEq)]
pub enum ProcessOutcome {
    Exit { exit: SandboxExit },
    /// The runner is gone and left no record of its end.
    Lost,
    SpawnFailed { message: String },
}

/// What the block says of its process: a `SandboxSpawnRequest` without what [`run_sandbox_attempt`] fills in.
#[derive(Clone, Debug, PartialEq)]
pub struct Spawnable {
    pub kind: SandboxKind,
    pub source: String,
    pub shell: Option<ShellKind>,
    pub cwd: String,
    pub env: IndexMap<String, String>,
    pub input: Option<Map<String, Value>>,
    pub memory_mb: Option<i64>,
    pub project_path: String,
}

fn process_wait(handle: &SandboxHandle, deadline_at: &Date) -> Result<WaitingOn> {
    Ok(WaitingOn::Process(ProcessWait {
        pid: handle.pid,
        starttime: handle.starttime,
        attempt_dir: handle.attempt_dir.clone(),
        deadline_at: deadline_at.to_iso_string()?,
        spawning: None,
        extra: Map::new(),
    }))
}

fn logs(stdout_bytes: i64, stderr_bytes: i64) -> NodeRunPatch {
    NodeRunPatch { logs: Some(WorkflowBlockLogs { stdout_bytes, stderr_bytes, origin: rt::Origin::new() }), ..NodeRunPatch::default() }
}

/// The runner is gone: what it left.
async fn read_end(ctx: &NodeExecutionContext, attempt_dir: &str) -> Result<ProcessOutcome> {
    let exit = ctx.services.sandbox.read_exit(attempt_dir).await?;
    ctx.set_waiting_on(None).await?;
    Ok(exit.map_or(ProcessOutcome::Lost, |exit| ProcessOutcome::Exit { exit }))
}

/// Spawn (or, after a restart, re-attach to) the attempt's process and wait for its end. The process's identity is persisted as the
/// block's WaitingOn right after the spawn.
pub async fn run_sandbox_attempt(ctx: &Rc<NodeExecutionContext>, spawn: Spawnable) -> Result<ProcessOutcome> {
    let sandbox = &ctx.services.sandbox;
    let handle: SandboxHandle;
    let deadline_at: Date;
    if let Some(WaitingOn::Process(resume)) = &ctx.resume_from {
        deadline_at = Date::parse(&resume.deadline_at);
        if resume.spawning == Some(true) {
            // The restart came between the pre-spawn marker and the handle: adopt the runner the spawn
            // recorded in handle.json, else read its exit; never spawn a second one.
            let Some(recorded) = sandbox.read_handle(&resume.attempt_dir).await? else {
                return read_end(ctx, &resume.attempt_dir).await;
            };
            handle = recorded;
            ctx.set_waiting_on(Some(process_wait(&handle, &deadline_at)?)).await?;
        } else {
            handle = SandboxHandle { pid: resume.pid, starttime: resume.starttime, attempt_dir: resume.attempt_dir.clone() };
        }
        if !sandbox.is_alive(&handle) {
            return read_end(ctx, &handle.attempt_dir).await;
        }
    } else {
        let attempt_dir = ctx.attempt_dir().await?;
        deadline_at = Date::new(ctx.services.clock.now().get_time() + ctx.timeout_ms);
        // On disk BEFORE the spawn: a restart in between finds the runner through handle.json.
        let marker = ProcessWait {
            pid: 0,
            starttime: 0,
            attempt_dir: attempt_dir.clone(),
            deadline_at: deadline_at.to_iso_string()?,
            spawning: Some(true),
            extra: Map::new(),
        };
        ctx.set_waiting_on(Some(WaitingOn::Process(marker))).await?;
        let Spawnable { kind, source, shell, cwd, env, input, memory_mb, project_path } = spawn;
        let request = SandboxSpawnRequest {
            kind,
            source,
            shell,
            cwd,
            env,
            input,
            memory_mb,
            project_path,
            attempt_dir,
            timeout_ms: ctx.timeout_ms,
            run_id: ctx.run_id.clone(),
            workflow_id: ctx.workflow.id.clone(),
        };
        handle = match sandbox.spawn(request).await {
            Ok(handle) => handle,
            Err(error) => return Ok(ProcessOutcome::SpawnFailed { message: error.message().to_owned() }),
        };
        ctx.set_waiting_on(Some(process_wait(&handle, &deadline_at)?)).await?;
    }
    let updated = ctx.clone();
    let on_logs: Rc<dyn Fn(i64, i64)> = Rc::new(move |stdout, stderr| updated.update(logs(stdout, stderr)));
    let exit = sandbox.wait(&handle, SandboxWaitOptions { deadline_at, signal: ctx.signal.clone(), on_logs: Some(on_logs) }).await?;
    ctx.update(logs(exit.stdout_bytes, exit.stderr_bytes));
    ctx.set_waiting_on(None).await?;
    Ok(ProcessOutcome::Exit { exit })
}

/// "30 minutes", "2 hours": for a timeout message.
pub fn describe_duration(ms: f64) -> String {
    let minutes = num::round(ms / 60_000.0);
    if minutes < 1.0 {
        return format!("{} seconds", num::to_string(num::max(1.0, num::round(ms / 1000.0))));
    }
    if minutes % 60.0 == 0.0 && minutes >= 60.0 {
        let hours = minutes / 60.0;
        return format!("{} hour{}", num::to_string(hours), if hours == 1.0 { "" } else { "s" });
    }
    format!("{} minute{}", num::to_string(minutes), if minutes == 1.0 { "" } else { "s" })
}
