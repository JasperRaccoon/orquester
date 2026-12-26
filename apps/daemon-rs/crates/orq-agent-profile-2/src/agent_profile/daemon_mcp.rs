//! Port of apps/daemon/src/agent-profile/daemon-mcp.ts
//!
//! Daemon-pointing MCP servers (unified MCP design 2026-10-15 §12.1, D-12): every MCP server an agent CLI would load that reaches THIS
//! daemon's full-trust `/mcp`, so Orquester can deny it inside the chats it launches (the manifest's `deny`) and the agent-profile panel can
//! say "Disabled inside Orquester chats".
//!
//! ## What is scanned
//! | Agent    | User config (per home)                                   | Project-level config                     |
//! |----------|----------------------------------------------------------|------------------------------------------|
//! | claude   | `<home>/.claude.json` `mcpServers`; `projects[<p>].mcpServers` (local scope, reported as `project`) | `<p>/.mcp.json` `mcpServers` |
//! | codex    | `<CODEX_HOME>/config.toml` `[mcp_servers.<n>]`           | `<p>/.codex/config.toml`                 |
//! | grok     | `<GROK_HOME>/config.toml` `[mcp_servers.<n>]`, plus the system `~/.claude.json` `mcpServers` Grok inherits | `<p>/.grok/config.toml` |
//! | opencode | `<dir>/{config.json,opencode.json,opencode.jsonc}` `mcp` | `<p>/opencode.json`, `<p>/opencode.jsonc` |
//!
//! A chat whose cwd is a subdirectory of its project loads the project-level configs of EVERY directory from the project root down to its
//! cwd; each server names the directory whose config holds it (`project_path`).
//!
//! Codex loads a project-level `.codex/config.toml` only where it TRUSTS the directory (probed on 0.159.0): in a git repository, each
//! directory from the repository root down to the cwd, a directory trusted when its own `[projects."<dir>"] trust_level` in that home's
//! `config.toml` is `"trusted"`, else when the repository root's is (an explicit `"untrusted"` wins; keys match exactly); outside a
//! repository, the cwd's directory alone, by its own entry. That is reported for display only (`loaded_by_homes`): a chat denies every Codex
//! server found whatever the trust, because the Codex session sends a harmless disabled stub for one its config does not define. For the
//! same reason every ancestor of a scanned project is read for a `.codex/config.toml` too, up to the filesystem root (Codex starts at its
//! project root, which may lie above an Orquester project).
//!
//! Homes: the daemon user's own (`home: "system"`) and **every managed account home** of the agent's family (`home: <account id>`; spec
//! S11). A file already read through another home (an account's `config.toml` is a symlink to the system one) is read once, under the first
//! home. Project-level files carry `home: "system"`.
//!
//! ## When a server is flagged (most specific reason wins)
//! 1. `bearer`: one of its header values, environment values or arguments, or an environment variable it names for its bearer
//!    (`bearer_token_env_var`, `env_http_headers`, `${VAR}`), is a credential this daemon's auth verifier accepts. The comparison is the
//!    verifier's own constant-time digest check: a value is never logged, stored, returned or echoed.
//! 2. `url`: its URL (or an argument that is a URL) resolves to this daemon's `/mcp`: a loopback host on the daemon's HTTP port, or one of
//!    the configured public origins, with path `/mcp`.
//! 3. `name`: it is named exactly `orquester` (Orquester's own in-chat server is injected at launch, never written to a config). Not for
//!    Codex: there Orquester's own server takes another name when the config has an `orquester`.
//!
//! Unreadable or unparsable files contribute nothing (logged by path, never by content).
use fastify::Fastify;
use indexmap::IndexMap;
use orq_agent_profile_infra_1::agent_profile::adapters::types::AgentHomes;
use orq_api_5::api_pkg::{AgentProfileAgentId, DaemonPointingReason, DaemonPointingServer};
use rt::LocalBoxFuture;
use rt::console::Logger;
use std::rc::Rc;

/// What the daemon knows about itself; injected by the daemon's wiring as an `Rc<dyn DaemonMcpIdentity>`. Never exposes the bearer.
pub trait DaemonMcpIdentity {
    /// The HTTP transport's own credential check (constant time); `false` when HTTP has no credential.
    fn verify_bearer(&self, token: &str) -> bool;
    /// The HTTP transport's port (loopback URLs on it reach `/mcp`).
    fn http_port(&self) -> Option<i64>;
    /// Other origins (`https://host[:port]`) that reach this daemon's HTTP transport.
    fn public_origins(&self) -> Vec<String>;
    /// The value of an environment variable a config names for its bearer (`bearer_token_env_var`, `${VAR}`).
    fn env(&self, name: &str) -> Option<String>;
}

/// TS `{ id: string; home: string }`: a managed account and its home.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DaemonMcpAccountHome {
    pub id: String,
    pub home: String,
}

/// Where the detector looks.
#[derive(Clone)]
pub struct DaemonMcpSources {
    /// The daemon user's own agent homes.
    pub homes: AgentHomes,
    /// Every managed account home of an agent family (`[]` for OpenCode).
    pub account_homes: Rc<dyn Fn(AgentProfileAgentId) -> LocalBoxFuture<'static, rt::Result<Vec<DaemonMcpAccountHome>>>>,
    /// Every project directory (`<workspaces>/<ws>/<project>`), for the panel's all-projects view.
    pub projects: Rc<dyn Fn() -> LocalBoxFuture<'static, rt::Result<Vec<String>>>>,
    /// The workspaces root: a `project_path` filter must realpath inside it.
    pub workspaces_root: Rc<dyn Fn() -> String>,
    /// Only `warn` is used.
    pub logger: Option<Rc<dyn Logger>>,
}

/// One server definition, normalised across the CLIs' shapes. Holds real values: never serialised or logged.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct McpCandidate {
    pub name: String,
    pub url: Option<String>,
    /// Every string a credential may hide in: header values, env values, arguments, the command.
    pub values: Vec<String>,
    /// Environment variable names whose value the CLI sends as (part of) a header.
    pub env_refs: Vec<String>,
}

/// Whether `text` is a URL that reaches this daemon's `/mcp`.
pub fn url_reaches_daemon(text: &str, port: Option<i64>, origins: &[String]) -> bool {
    todo!()
}

/// Why `candidate` points at this daemon, or `None`. Never fails, never logs a value.
pub fn pointing_reason(candidate: &McpCandidate, identity: &dyn DaemonMcpIdentity) -> Option<DaemonPointingReason> {
    todo!()
}

/// One Codex home's project trust table (`[projects."<dir>"] trust_level`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct CodexHomeTrust {
    /// `"system"` or a managed account id.
    pub home: String,
    /// Directory → trust level, as written and by real path.
    pub levels: IndexMap<String, String>,
}
/// Each Codex home's trust table.
pub type CodexTrust = Vec<CodexHomeTrust>;

/// [`DaemonMcpDetector::detect`]'s options.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct DaemonMcpDetectOptions {
    /// Only this project's configs (an absolute path under the workspaces root); `None` or empty: every project's.
    pub project_path: Option<String>,
    /// A directory inside `project_path`: every directory's configs from the project down to it. Needs `project_path`.
    pub cwd: Option<String>,
}

/// Finds the MCP servers that point at this daemon. Shared as `Rc<DaemonMcpDetector>`.
pub struct DaemonMcpDetector {
    identity: Rc<dyn DaemonMcpIdentity>,
    sources: DaemonMcpSources,
}

impl DaemonMcpDetector {
    /// `new DaemonMcpDetector(identity, sources)`.
    pub fn new(identity: Rc<dyn DaemonMcpIdentity>, sources: DaemonMcpSources) -> Self {
        Self { identity, sources }
    }

    /// The reason `candidate` would be flagged, or `None` (a card preview's check).
    pub fn check(&self, candidate: &McpCandidate) -> Option<DaemonPointingReason> {
        pointing_reason(candidate, &*self.identity)
    }

    /// Every flagged server: user configs of every home, and project-level configs: of `project_path` only when given (the chat manifest;
    /// with `cwd`, of every directory from it down to `cwd`), else of every project (the panel). Refuses (`AgentProfileError`, 400) a `cwd`
    /// without `project_path`, and a path outside the workspaces root or the project.
    pub async fn detect(&self, options: DaemonMcpDetectOptions) -> rt::Result<Vec<DaemonPointingServer>> {
        todo!()
    }
}

/// The Codex homes that load the project-level `.codex/config.toml` in `dir` for a chat in `cwd` (see the module header): `dir` is one of the
/// layers Codex reads there, and that home trusts it.
pub fn codex_loading_homes(dir: &str, cwd: &str, git_root: Option<&str>, trust: &[CodexHomeTrust]) -> Vec<String> {
    todo!()
}

/// Every `<root>/<workspace>/<project>` directory (hidden names skipped). A PROJECT that is a symlink to a directory is listed too (one
/// level, the project's own link, never a workspace's) by the path of its link: its chats load its configs through it. A deliberate exception
/// to realpath containment, for this detection read only (`session-tools/README.md`). Never fails: an unreadable directory is empty.
pub async fn list_project_dirs(workspaces_root: &str) -> Vec<String> {
    todo!()
}

/// The current definition of an MCP item (agent, item id), as a candidate (real values, daemon-side only).
pub type CurrentMcpCandidate = Rc<dyn Fn(AgentProfileAgentId, String) -> LocalBoxFuture<'static, rt::Result<Option<McpCandidate>>>>;

rt::string_enum! {
    /// TS `mode: "local" | "remote"`: the transport the routes are registered on.
    pub enum DaemonMcpRoutesMode { Local = "local", Remote = "remote" }
}

/// TS `registerDaemonMcpServersRoutes`'s `deps`.
#[derive(Clone)]
pub struct DaemonMcpServersRoutesDeps {
    pub detector: Rc<DaemonMcpDetector>,
    pub mode: DaemonMcpRoutesMode,
    /// Absent: a check's `id` adds nothing.
    pub current: Option<CurrentMcpCandidate>,
}

/// Registers `GET AGENT_PROFILE_DAEMON_MCP_SERVERS_ROUTE` (both transports) and, on the local transport only, `POST
/// DAEMON_MCP_SERVERS_CHECK_ROUTE`: the check takes candidate values (possibly a credential), so it is trusted local control only.
pub fn register_daemon_mcp_servers_routes(app: &Fastify, deps: DaemonMcpServersRoutesDeps) {
    todo!()
}
