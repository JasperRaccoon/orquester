//! Port of apps/daemon/src/agent-host/adapters/claude/box-launch.ts
//!
//! Claude adapter: a session whose CLI runs in a box (spec 2026-10-19 §7, §8.4, §8.5).
//!
//! The SDK still runs here and still builds the command line; its `spawn_claude_code_process` hook starts that command in the box
//! (`boxes/claude_process.rs`). What differs from a host launch is decided here, once per start:
//!
//! - the box's `claude` (resolved, or installed, in the box), the box cwd and the box env (`boxes/box_env.rs`: no `ANTHROPIC_*`, no
//!   `CLAUDE_CODE_OAUTH_TOKEN`, which switches the default model to Sonnet);
//! - its login: a brokered ACCESS token in a refresh-token-free `<box config dir>/.credentials.json` (0600, atomic), which the running CLI
//!   re-reads on its next request, so it is rewritten with a fresh grant whenever the token has under 30 minutes left: before and after a
//!   turn, and by a timer mid-turn (`token_policy.rs`), with no restart (spikes doc (a)); at once whenever the account's login on this machine
//!   is renewed, which revokes the token the box holds; and when the API refuses it ([`is_box_login_refusal`]);
//! - the MCP servers of the account's own config (user and local scope of its `.claude.json`) and a profile's `--mcp-config`, rewritten so every
//!   server that must run here is reached through `orq-agent mcp-bridge` under the same name (dynamic `mcpServers` replace a same-named server of
//!   another scope); a "Run in box" server keeps running in the box, its env and header secrets moved into the CLI's process env (`${VAR}` in the
//!   file, the value in env);
//! - attachments are copied into the box at their own (mapped) path when a turn names them (`BoxLaunch::adapter_context`).
//!
//! Host-side readers (history, the goal transcript, forks) keep reading the host's account home, which the transcript mirror keeps current after
//! every turn (spec §8.5).
use indexmap::IndexMap;
use orq_adapter_claude_2::agent_host::adapters::claude::profile_launch::{ClaudeProfileLaunch, ClaudeProfileLaunchContents, ClaudeProfileLaunchFiles};
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterContext, StartSessionInput};
use orq_agent_host_boxes_1::agent_host::boxes::BoxLaunch;
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadBox;
use orq_agent_isolation_1::agent_isolation::claude_names::{ClaudeNamesFs, Doc};
use rt::{Env, LocalBoxFuture, Result};
use serde_json::Value;
use std::rc::Rc;

/// Everything a box start hands `ClaudeSession`. Holds SECRETS (`env`, `profile_launch`): no `Debug`.
#[derive(Clone)]
pub struct ClaudeBoxSession {
    pub launch: Rc<BoxLaunch>,
    /// The BOX cwd the SDK starts the CLI in.
    pub cwd: String,
    /// The box's `claude`.
    pub executable_path: String,
    /// The box env, the brokered token in it. Never logged.
    pub env: Env,
    /// Removed from `orq-agent`'s own environment.
    pub env_unset: Vec<String>,
    /// Bridged servers that replace the account's own same-named ones (SDK `mcpServers`).
    pub mcp_servers: IndexMap<String, Doc>,
    /// The profile's launch with its servers rewritten for the box; absent for a Global chat.
    pub profile_launch: Option<ClaudeProfileLaunch>,
}

/// A CLI frame saying the API refused the box's login (`BoxLaunch::renew_rejected_login`): an `api_retry` after a 401, one per attempt (CLI
/// 2.1.307 re-reads its login file after a 401 and retries with a token it finds changed there), or the assistant error that ends the request.
pub fn is_box_login_refusal(message: &Value) -> bool {
    todo!()
}

/// A profile's launch files at their box paths (the host paths, mapped).
pub fn box_profile_files(files: &ClaudeProfileLaunchFiles, launch: &BoxLaunch) -> ClaudeProfileLaunchFiles {
    ClaudeProfileLaunchFiles { dir: launch.to_box(&files.dir), settings: launch.to_box(&files.settings), mcp_config: launch.to_box(&files.mcp_config) }
}

/// Write a profile chat's launch files into the box (0600, under a fresh 0700 directory); `files` are the HOST paths. After the rewrite they
/// hold no MCP secret of a host-run server; a "Run in box" server's secrets are `${VAR}` references whose values ride the CLI's env.
pub async fn write_box_profile_files(launch: &BoxLaunch, files: &ClaudeProfileLaunchFiles, contents: &ClaudeProfileLaunchContents) -> Result<()> {
    todo!()
}

/// Remove them from the box (`files` are the HOST paths); never fails (a box that is gone took them with it).
pub async fn remove_box_profile_files(launch: &BoxLaunch, files: &ClaudeProfileLaunchFiles) {
    todo!()
}

/// Where a box thread's profile launch reads the project: [`LoadBoxProfileLaunch`]'s argument, and what goes in `ClaudeProfileLaunchWhere`'s
/// `project_fs` and `home`.
#[derive(Clone)]
pub struct ClaudeBoxProject {
    /// The project's files, read in the box (host paths mapped).
    pub project_fs: Rc<dyn ClaudeNamesFs>,
    /// The box's home, where the project walk stops.
    pub home: String,
}

/// The thread's profile launch (`load_claude_profile_launch`), or `None` for a Global thread.
pub type LoadBoxProfileLaunch = Rc<dyn Fn(ClaudeBoxProject) -> LocalBoxFuture<'static, Result<Option<ClaudeProfileLaunch>>>>;

/// [`prepare_claude_box_session`]'s argument.
#[derive(Clone)]
pub struct PrepareClaudeBoxSessionInput {
    pub context: AdapterContext,
    pub start: StartSessionInput,
    /// TS's non-null `start.box`, given apart: `start.box_` is not read.
    pub box_: HostThreadBox,
    pub host_env: Env,
    pub resume_session_id: Option<String>,
    /// Called once the launch is up, with the project's files read in the box.
    pub load_profile_launch: LoadBoxProfileLaunch,
}

/// Prepare a box start: launch (sync, CLI, version gate), token, env, MCP rewrite. Fails with a `BoxLaunchError` the chat shows; whatever was
/// registered is released on a failure.
pub async fn prepare_claude_box_session(input: PrepareClaudeBoxSessionInput) -> Result<ClaudeBoxSession> {
    todo!()
}
