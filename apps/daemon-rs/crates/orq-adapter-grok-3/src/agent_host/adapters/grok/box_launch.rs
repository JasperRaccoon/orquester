//! Port of apps/daemon/src/agent-host/adapters/grok/box-launch.ts
//!
//! Grok adapter: `grok agent stdio` in a box (spec 2026-10-19 §7, §8.4, §8.5).
//!
//! - The launch (`boxes/mod.rs`): the System account refused, the account home (or the profile's prepared home) synced, the session's files
//!   pushed for a `session/load`, the box's `grok` resolved or installed.
//! - Login: no credential file, but `orq-agent token grok --account <id>`, run by Grok itself whenever it needs a token (`launch.rs`,
//!   `GROK_AUTH_PROVIDER_COMMAND` and the overlay's `[auth]` table). The overlay is written into the box, beside the host's at the same path.
//! - MCP: Grok loads the servers of its config files (its own `config.toml`, the Claude-compat `.claude.json`/`.mcp.json`), read by `grok
//!   inspect --json` IN the box, their definitions read from those files on the host (the source of truth; the box's are copies) or, for a
//!   project's own file, in the box. Each one that must run here becomes a same-named ACP stdio entry of the bridge, which REPLACES the
//!   config's server (`session_tools.rs`); a "Run in box" one is replaced the same way by its host definition, so its env and header values
//!   (blanked in the box's copy) reach Grok in memory.
//! - An Agent Profile chat: the prepared home's `config.toml` denies every plugin Grok discovers but the profile's own, discovered by `grok
//!   inspect --json` IN the box ([`box_grok_plugin_names`]), since the box's Grok loads the box's plugins. The file is rendered on this machine
//!   (the home's source of truth) once the launch is up, then synced into the box again (`BoxLaunch::sync_profile`).
use super::profile_launch::GrokPluginInspect;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::McpServer;
use orq_adapter_grok_2::agent_host::adapters::grok::session_tools::GrokBoxMcpServers;
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterContext, AdapterLogger, StartSessionInput};
use orq_agent_host_boxes_1::agent_host::boxes::BoxLaunch;
use orq_agent_host_support_1::agent_host::host_protocol::HostThreadBox;
use orq_api_1::api_pkg::box_protocol::BoxPathMap;
use orq_boxes_1::boxes::contracts::BoxConnection;
use rt::{Env, Result};
use std::rc::Rc;

/// What `GrokSession` gets for a box start.
#[derive(Clone)]
pub struct GrokBoxLaunch {
    pub launch: Rc<BoxLaunch>,
    /// Removed from `orq-agent`'s own environment.
    pub env_unset: Vec<String>,
    /// The bridged (and "Run in box") servers and our own server's bridge, for `session/new` / `session/load`.
    pub mcp: GrokBoxMcpServers,
}

/// Prepare the box for `input`'s start (`input.box_` is TS's non-null `box`, given apart). Fails with the box service's `BoxLaunchError`, or
/// when the host has no box service.
pub async fn launch_grok_in_box(
    context: &AdapterContext,
    input: &StartSessionInput,
    box_: HostThreadBox,
    config_root: Option<&str>,
) -> Result<Rc<BoxLaunch>> {
    todo!()
}

/// What `grok inspect --json` may print (the host's cap, `agent_isolation/grok.rs`).
const INSPECT_MAX_BYTES: usize = 8 * 1024 * 1024;
const INSPECT_TIMEOUT_MS: i64 = 30_000;
/// A config file `grok inspect` names as a server's source is read from the box up to this size.
const CONFIG_SOURCE_MAX_BYTES: i64 = 1024 * 1024;

/// `grok_discovered_plugin_names` run in the box: the same contract (host paths and a host-built env in, the names or an error text out), with
/// `grok_bin` the box's `grok`, the env and cwd mapped to the box.
pub fn box_grok_plugin_names(launch: &Rc<BoxLaunch>) -> GrokPluginInspect {
    todo!()
}

/// A config file's text: the host's copy when it has one (the source of truth), else the box's, up to 1 MiB; `None` when neither can be read.
/// `paths` and `connection` are the `BoxLaunch`'s.
pub async fn read_config_source(paths: &BoxPathMap, connection: &Rc<dyn BoxConnection>, box_path: &str) -> Option<String> {
    todo!()
}

/// [`grok_box_mcp_servers`]' input.
#[derive(Clone)]
pub struct GrokBoxMcpServersInput {
    pub launch: Rc<BoxLaunch>,
    /// The box env.
    pub env: Env,
    pub env_unset: Vec<String>,
    /// Host cwd.
    pub cwd: String,
    pub logger: Rc<dyn AdapterLogger>,
}

/// The servers Grok would load in the box, planned and registered for the bridge, and each "Run in box" one given again with its host
/// definition. A failing inspect leaves every server as the box's config has it (logged): the session still starts. `Err` when the bridge
/// cannot be registered.
pub async fn grok_box_mcp_servers(input: GrokBoxMcpServersInput) -> Result<Vec<McpServer>> {
    todo!()
}
