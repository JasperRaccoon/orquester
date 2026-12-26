//! Port of apps/daemon/src/agent-host/boxes/box-tools.ts
//!
//! Short commands in a box (spec 2026-10-19 §8.5): the box's login PATH, resolving an agent CLI there (`command -v` / `where.exe`,
//! never the host's PATH), installing it on first use with the registry's own install command, and the `--version` probe.
//!
//! Every command is bounded and killed at its deadline. Output is kept in memory up to a cap; nothing here logs a command's output.
use orq_api_agent_chat_13::api_pkg::agent_chat::AgentAdapterId;
use orq_boxes_1::boxes::contracts::BoxConnection;
use rt::process::Signal;
use rt::{Env, Promise, Result};
use std::rc::Rc;

/// How a [`run_in_box`] command ended, its output decoded and capped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxCommandResult {
    pub code: Option<i64>,
    pub signal: Option<Signal>,
    pub stdout: String,
    pub stderr: String,
}

const DEFAULT_COMMAND_TIMEOUT_MS: i64 = 30_000;
const DEFAULT_OUTPUT_CAP: usize = 256 * 1024;
/// An install downloads a CLI: generous, still bounded.
pub const BOX_INSTALL_TIMEOUT_MS: i64 = 10 * 60_000;

/// What [`run_in_box`] runs.
#[derive(Clone, Debug, Default)]
pub struct RunInBoxInput {
    pub command: String,
    pub args: Vec<String>,
    pub env: Env,
    pub env_unset: Vec<String>,
    /// Absent: the box user's home.
    pub cwd: Option<String>,
    pub stdin: Option<String>,
    /// Default 30 s.
    pub timeout_ms: Option<i64>,
    /// Per stream, default 256 KiB.
    pub max_output_bytes: Option<usize>,
    /// Named in the deadline's error.
    pub label: String,
}

/// Run one short command in the box and collect its output. Fails only on a spawn failure or the deadline.
pub async fn run_in_box(connection: &Rc<dyn BoxConnection>, input: RunInBoxInput) -> Result<BoxCommandResult> {
    todo!()
}

/// The PATH a login shell in the box has, plus the installers' usual bin dirs: what a user's own terminal in the box resolves
/// commands against. Probed once per connection object, and again with `refresh` (after an install). The probe starts now.
pub fn box_login_path(connection: &Rc<dyn BoxConnection>, refresh: bool) -> Promise<String> {
    todo!()
}

/// The absolute path `bin` resolves to in the box under `path`, or `None`.
pub async fn resolve_box_command(connection: &Rc<dyn BoxConnection>, bin: &str, path: &str) -> Option<String> {
    todo!()
}

/// Options of [`ensure_box_agent_cli`].
#[derive(Clone, Default)]
pub struct EnsureBoxAgentCliInput {
    /// The box's login PATH ([`box_login_path`]).
    pub path: String,
    pub env: Env,
    pub on_progress: Option<Rc<dyn Fn(&str)>>,
    /// Orquester may install system packages in the box (`HostThreadBox::system_packages`).
    pub system_packages: bool,
    /// Overrides the registry's install command (tests).
    pub install_command: Option<String>,
}

/// What [`ensure_box_agent_cli`] found or installed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoxAgentCli {
    /// Absolute box path.
    pub bin: String,
    /// The PATH it was found under: a later one than the input's after an install.
    pub path: String,
    pub installed: bool,
}

/// The agent CLI's absolute path in the box. A box without it gets it installed now with the registry's own install command (the same
/// one Settings → Agents runs on the host), through the box's login PATH, after Node.js where that command needs npm and the box has
/// none; a failed install is a [`BoxLaunchError`](super::errors::BoxLaunchError) the chat shows.
pub async fn ensure_box_agent_cli(connection: &Rc<dyn BoxConnection>, adapter: AgentAdapterId, input: EnsureBoxAgentCliInput) -> Result<BoxAgentCli> {
    todo!()
}

/// What [`probe_box_version`] runs.
#[derive(Clone, Debug, Default)]
pub struct ProbeBoxVersionInput {
    pub bin: String,
    pub env: Env,
    pub env_unset: Vec<String>,
    /// Default `["--version"]`.
    pub args: Option<Vec<String>>,
}

/// `<bin> --version` in the box: its first line, or `None`.
pub async fn probe_box_version(connection: &Rc<dyn BoxConnection>, input: ProbeBoxVersionInput) -> Option<String> {
    todo!()
}
