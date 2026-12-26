//! Port of apps/daemon/src/agent-host/adapters/codex/box-launch.ts
//!
//! Codex adapter: `codex app-server` in a box (spec 2026-10-19 §7, §8.4, §8.5).
//!
//! - The launch (`boxes/mod.rs`): the System account refused, the config (the account home, or a profile's prepared home) synced, the thread's
//!   rollout pushed for a resume, and the box's `codex` resolved (installed with `npm i -g @openai/codex` when the box has none) and
//!   version-gated.
//! - The child runs with the box env and `CODEX_HOME` mapped; it holds no `auth.json`: the session logs it in with `chatgptAuthTokens` and
//!   answers its refresh requests through the broker.
//! - Orquester's session tools reach it through `orq-agent mcp-bridge`: the endpoint and its credential stay here, so the box gets no bearer env
//!   variable at all.
use orq_adapter_codex_5::agent_host::adapters::codex::profile::CodexProfileLaunch;
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterContext, StartSessionInput};
use orq_agent_host_boxes_1::agent_host::boxes::BoxLaunch;
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_plan::McpBridgeArgv;
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadBox;
use rt::{Env, Result};
use std::rc::Rc;

/// Prepare the box start and gate the box's `codex` version. `box_` is `input`'s own; `codex_home` a HOST path. Fails with a `BoxLaunchError` the
/// chat shows, the launch closed.
pub async fn launch_codex_in_box(context: &AdapterContext, input: &StartSessionInput, box_: &HostThreadBox, codex_home: Option<&str>) -> Result<Rc<BoxLaunch>> {
    todo!()
}

/// The session-tool endpoint and its credential, which stay on this side. No `Debug`: the token must not reach a log.
#[derive(Clone, PartialEq, Eq)]
pub struct CodexBoxGrant {
    pub url: String,
    pub token: String,
}

/// [`codex_box_session_pieces`]'s input. Every path is the HOST's.
#[derive(Clone)]
pub struct CodexBoxSessionPiecesInput {
    pub launch: Rc<BoxLaunch>,
    pub host_env: Env,
    pub cwd: String,
    pub codex_home: Option<String>,
    pub profile: Option<CodexProfileLaunch>,
    pub grant: Option<CodexBoxGrant>,
}

/// What a `CodexSession` gets for a box start. Every path is the BOX's.
#[derive(Clone)]
pub struct CodexBoxSessionPieces {
    pub env: Env,
    pub env_unset: Vec<String>,
    pub cwd: String,
    pub codex_home: Option<String>,
    pub profile: Option<CodexProfileLaunch>,
    /// The session-tool bridge's argv.
    pub bridge: Option<McpBridgeArgv>,
}

/// The box env, cwd, home, profile and session-tool bridge of a box start.
pub async fn codex_box_session_pieces(input: CodexBoxSessionPiecesInput) -> Result<CodexBoxSessionPieces> {
    todo!()
}
