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
use crate::plugins::session_env::session_node_options;
use indexmap::IndexMap;
use orq_agent_host_support_2::agent_host::support::leftover_processes::AGENT_LAUNCH_ENV_VAR;
use orq_root_5::tmux::session_path;
use rt::{Env, Error, Result, env, json, os, re};

#[cfg(test)]
#[path = "env_test.rs"]
mod env_test;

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

fn current_user() -> Option<String> {
    os::user_info().map(|user| user.username).ok().or_else(|| env::get("USER")).or_else(|| env::get("LOGNAME"))
}

/// The default `<appdir>/tmp`: the daemon's own TMPDIR (systemd points it there), else the OS's.
pub fn default_sandbox_tmp_dir() -> String {
    env::truthy("TMPDIR").unwrap_or_else(os::tmpdir)
}

/// The attempt's environment. Fails on an env name that is not a shell identifier or a value with a NUL byte (neither can reach a child process intact).
pub fn build_sandbox_env(input: &SandboxEnvInput) -> Result<Env> {
    let mut env = Env::from_iter([
        ("PATH".to_owned(), session_path()),
        ("HOME".to_owned(), env::truthy("HOME").unwrap_or_else(os::homedir)),
        ("LANG".to_owned(), env::truthy("LANG").unwrap_or_else(|| "C.UTF-8".to_owned())),
        ("TERM".to_owned(), "dumb".to_owned()),
        ("TMPDIR".to_owned(), input.tmp_dir.clone()),
    ]);
    if let Some(user) = current_user().filter(|user| !user.is_empty()) {
        env.insert("USER".to_owned(), user);
    }
    for (name, value) in &input.env {
        if !re!(r"^[A-Za-z_][A-Za-z0-9_]*$").test(name) {
            return Err(Error::new(format!("Invalid environment variable name: {}", json::quote(name))));
        }
        if value.contains('\0') {
            return Err(Error::new(format!("The environment variable {name} holds a value that cannot be passed to a process.")));
        }
        env.insert(name.clone(), value.clone());
    }
    if let Some(node_options) = session_node_options(env.get("NODE_OPTIONS").map(String::as_str)) {
        env.insert("NODE_OPTIONS".to_owned(), node_options);
    }
    env.insert(WORKFLOW_RUN_ID_ENV_VAR.to_owned(), input.run_id.clone());
    env.insert(WORKFLOW_ID_ENV_VAR.to_owned(), input.workflow_id.clone());
    env.insert(AGENT_LAUNCH_ENV_VAR.to_owned(), rt::crypto::random_uuid());
    Ok(env)
}
