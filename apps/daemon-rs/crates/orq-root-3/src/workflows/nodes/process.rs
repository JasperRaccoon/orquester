//! Port of apps/daemon/src/workflows/nodes/process.ts
//!
//! Automated workflows, running one sandbox attempt for a code or shell block, resumable across a daemon restart through the
//! `process` WaitingOn (spec §5.6, §5.8).
use indexmap::IndexMap;
use orq_config_3::config_pkg::ShellKind;
use orq_workflows_1::workflows::contracts::{NodeExecutionContext, SandboxExit, SandboxKind};
use rt::Result;
use rt::json::{Map, Value};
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

/// Spawn (or, after a restart, re-attach to) the attempt's process and wait for its end. The process's identity is persisted as the
/// block's WaitingOn right after the spawn.
pub async fn run_sandbox_attempt(ctx: &Rc<NodeExecutionContext>, spawn: Spawnable) -> Result<ProcessOutcome> {
    todo!("{} {}", ctx.run_id, spawn.kind)
}

/// "30 minutes", "2 hours": for a timeout message.
pub fn describe_duration(ms: f64) -> String {
    todo!("{ms}")
}
