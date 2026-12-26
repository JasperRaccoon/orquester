//! Port of apps/daemon/src/workflows/sandbox/env.ts
//!
//! Automated workflows: the environment of a sandbox attempt (spec §5.6).
//!
//! Built explicitly, NEVER a copy of the daemon's own environment (the `session_env_base` rule: that one holds `ORQUESTER_HTTP_PASSWORD` and push secrets,
//! none of which a workflow script has any business seeing). What a script gets:
//!
//! ```text
//! PATH      session_path(): the terminal sessions' PATH, wider than the daemon's under systemd
//! HOME, USER, LANG, TERM=dumb
//! TMPDIR    <appdir>/tmp (`/tmp` is unavailable under ProtectSystem=strict)
//! ORQUESTER_WORKFLOW_RUN_ID, ORQUESTER_WORKFLOW_ID
//! ORQUESTER_AGENT_LAUNCH  one fresh UUID per attempt: the launch marker every descendant inherits, so
//!                         Settings → System lists (and can kill) a leftover
//! + the block's own env (already rendered; secrets allowed there by the user's choice)
//! NODE_OPTIONS  the block's own, with the plugins' preload appended while one is active (plugins spec
//!               §3.3); absent when neither is set
//! ```
//!
//! The workflow ids and the launch marker are set LAST: a block's env cannot shadow them.
use indexmap::IndexMap;
use rt::{Env, Result};

const WORKFLOW_RUN_ID_ENV_VAR: &str = "ORQUESTER_WORKFLOW_RUN_ID";
const WORKFLOW_ID_ENV_VAR: &str = "ORQUESTER_WORKFLOW_ID";

/// What [`build_sandbox_env`] builds an environment for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SandboxEnvInput {
    pub run_id: String,
    pub workflow_id: String,
    /// The block's env (rendered).
    pub env: IndexMap<String, String>,
    /// `<appdir>/tmp`.
    pub tmp_dir: String,
}

/// The default `<appdir>/tmp`: the daemon's own TMPDIR (systemd points it there), else the OS's.
pub fn default_sandbox_tmp_dir() -> String {
    todo!()
}

/// The attempt's environment. Fails on an env name that is not a shell identifier or a value with a NUL byte (neither can reach a child process intact).
pub fn build_sandbox_env(input: &SandboxEnvInput) -> Result<Env> {
    todo!()
}
