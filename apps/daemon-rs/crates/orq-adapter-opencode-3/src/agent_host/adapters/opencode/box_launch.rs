//! Port of apps/daemon/src/agent-host/adapters/opencode/box-launch.ts
//!
//! OpenCode adapter: `opencode serve` in a box (spec 2026-10-19 §7, §8.4, §8.5, §17 item 5).
//!
//! - The server runs in the box (`server.rs`, a box entry of the pool): its port is a free one there, its HTTP is forwarded to a loopback
//!   port here (`BoxConnection::forward_to_host`), and every client, the health check included, talks to the forwarded port.
//! - Logins: OpenCode in a box works with API-key providers only. The host's `auth.json` never goes to the box; each API key in it rides the
//!   server's `OPENCODE_CONFIG_CONTENT` (process env) as `provider.<id>.options.apiKey`. A provider signed in with OAuth refuses the launch
//!   with a clear message: its refresh token must never leave the host.
//! - MCP: the servers of the global config (`opencode.json[c]` under the config dir) that must run here are bridged through the same
//!   `OPENCODE_CONFIG_CONTENT`, which OpenCode merges over its config files.
use orq_agent_host_boxes_1::agent_host::adapter::AdapterContext;
use orq_agent_host_boxes_1::agent_host::boxes::BoxLaunch;
use orq_agent_host_support_1::agent_host::host_protocol::{HostThreadBox, HostThreadProfile};
use orq_api_agent_chat_13::api_pkg::agent_chat::AccountHome;
use rt::{Env, LocalBoxFuture, Result};
use serde_json::{Map, Value};
use std::rc::Rc;

/// What a starting box server registered. No `Debug`: `content` holds API keys.
#[derive(Clone)]
pub struct OpenCodeBoxConfig {
    /// What to merge into `OPENCODE_CONFIG_CONTENT`: the API keys and the bridged servers.
    pub content: Map<String, Value>,
    /// [`Self::release`].
    pub release: Rc<dyn Fn() -> LocalBoxFuture<'static, ()>>,
}
impl OpenCodeBoxConfig {
    /// Ends the registrations: the pool calls it when the server is gone.
    pub fn release(&self) -> LocalBoxFuture<'static, ()> {
        (self.release)()
    }
}

/// The pieces a box server of the pool starts with. A clone is another handle on the same launch.
#[derive(Clone)]
pub struct OpenCodeBoxServer {
    pub launch: Rc<BoxLaunch>,
    /// The server's box env (`boxes/box_env.rs`).
    pub env: Env,
    pub env_unset: Vec<String>,
    /// [`Self::config_content`].
    pub config_content: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<OpenCodeBoxConfig>>>,
}
impl OpenCodeBoxServer {
    /// Called only when the pool really STARTS a server with these pieces: registers the bridged MCP servers (owned by that server, not by any
    /// one thread, since its threads come and go) and answers what to merge into the config content, plus the release.
    pub fn config_content(&self) -> LocalBoxFuture<'static, Result<OpenCodeBoxConfig>> {
        (self.config_content)()
    }
}

/// The part of a `StartSessionInput` a box server needs; a fork, which has no cursor, builds one too.
#[derive(Clone, Debug)]
pub struct OpenCodeBoxStart {
    pub thread_id: String,
    pub home: AccountHome,
    /// HOST path.
    pub cwd: String,
    pub box_: HostThreadBox,
    pub profile: Option<HostThreadProfile>,
    pub resume_cursor: Option<Value>,
}
impl OpenCodeBoxStart {
    /// The required fields; no profile, no cursor.
    pub fn new(thread_id: impl Into<String>, home: AccountHome, cwd: impl Into<String>, box_: HostThreadBox) -> Self {
        Self { thread_id: thread_id.into(), home, cwd: cwd.into(), box_, profile: None, resume_cursor: None }
    }
}

/// [`prepare_open_code_box_server`]'s input.
#[derive(Clone)]
pub struct PrepareOpenCodeBoxServerInput<'a> {
    pub context: &'a AdapterContext,
    pub start: OpenCodeBoxStart,
    /// The project's launcher env (`build_env`), host-shaped.
    pub host_env: Env,
}

/// Launch into the box: sync, the box's `opencode` (installed on first use), its version gate, the API-key logins and the MCP bridge. Fails
/// with a `BoxLaunchError` the chat shows, or when the host has no box service.
pub async fn prepare_open_code_box_server(input: PrepareOpenCodeBoxServerInput<'_>) -> Result<OpenCodeBoxServer> {
    todo!()
}

/// Deep-merge `extra` over a JSON config text (`OPENCODE_CONFIG_CONTENT`); objects merge, the rest replaces. A `base` that is not a JSON
/// object counts as an empty one.
pub fn merge_open_code_config_content(base: &str, extra: &Map<String, Value>) -> String {
    todo!()
}
