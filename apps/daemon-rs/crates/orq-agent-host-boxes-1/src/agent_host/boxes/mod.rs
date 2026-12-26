//! Port of apps/daemon/src/agent-host/boxes/index.ts
//!
//! Agent host: agent CLIs in boxes (spec 2026-10-19 §7, §8.4, §8.5).
//!
//! An agent chat whose project is a box runs its CLI IN the box and behaves like a host chat. The adapters stay the owners of their
//! protocols; what is box-specific is here, behind two objects:
//!
//! - [`AgentHostBoxes`], one per host (`AdapterContext::boxes`): the box connections, the token broker and sync clients, the Claude token
//!   restart policy, the turn-start mark and turn-end mirror, the checkpoint git runners.
//! - [`BoxLaunch`], one per CLI start ([`AgentHostBoxes::launch`]): refuses the System account, waits for the box, syncs the CLI's config
//!   (and its transcript, on a resume), resolves (or installs) the CLI in the box, and then gives the adapter everything it needs to start
//!   it there: box paths, the box env, the remote spawn, brokered tokens, file writes into the box and the MCP bridge registrations.
//!
//! Module map: here `connections.rs`, `claude_process.rs` (the SDK's `SpawnedProcess`), `box_env.rs`, `daemon_client.rs` (token + sync
//! routes) and `token_policy.rs`; in `orq-agent-host-orchestration-1` `launch_info.rs` (the launch field and path mapping),
//! `remote_child.rs` (the remote `ProviderChild`), `box_tools.rs` (PATH, `command -v`, installs, `--version`), `mcp_plan.rs` /
//! `mcp_bridge_registry.rs` (the bridge) and `../checkpoints/box_git.rs`.
pub mod box_env;
pub mod claude_process;
pub mod connections;
pub mod daemon_client;
pub mod token_policy;

use self::box_env::BoxEnvResult;
use self::connections::BoxConnectionPool;
use self::daemon_client::{BoxSyncClient, BoxTokenSource};
use self::token_policy::BoxTokenTracker;
use super::adapter::{AdapterContext, AdapterLogger};
use async_trait::async_trait;
use claude_sdk::SpawnClaudeCodeProcess;
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_orchestration_1::agent_host::boxes::errors::BoxLaunchErrorCode;
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_plan::{McpBridgeArgv, McpBridgePlan, McpServerSpec};
use orq_agent_host_orchestration_1::agent_host::checkpoints::git::GitRunner;
use orq_agent_host_session_tools_1::agent_host::support::spawn::{ProviderChild, SpawnProviderChildOptions};
use orq_agent_host_support_1::agent_host::host_protocol::{HostThreadBox, HostThreadProfile};
use orq_agent_host_support_2::agent_host::support::env::account_home_env_var;
use orq_api_5::api_pkg::{BoxPathMap, BoxSysInfo};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AccountHome, AgentAdapterId};
use orq_boxes_1::boxes::contracts::{AgentTokenGrant, BoxConnection, BoxFileData, BoxSyncAgent};
use orq_boxes_github_1::boxes::broker::credentials::CredentialFiles;
use rt::abort::AbortSignal;
use rt::events::Subscription;
use rt::{Env, LocalBoxFuture, Promise, Result};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::{Rc, Weak};

pub use self::connections::BoxConnector;
pub use orq_agent_host_orchestration_1::agent_host::boxes::errors::BoxLaunchError;
/// A remote child's outcome is a local one's: re-exported for adapters that only import this module.
pub use orq_agent_host_orchestration_1::agent_host::boxes::remote_child::BoxProviderChild;
pub use orq_agent_host_session_tools_1::agent_host::support::spawn::ChildExitReason;

/// How long a SIGKILLed leftover CLI may take to be reported gone before the start fails.
const LEFTOVER_STOP_DEADLINE_MS: i64 = 15_000;

/// The agents that run in a box: TS `TokenAgent | "opencode"`. Claude, Codex and Grok take a brokered token; OpenCode uses API-key providers.
pub type BoxLaunchAgent = BoxSyncAgent;

/// What [`AgentHostBoxes::launch`] prepares.
#[derive(Clone)]
pub struct BoxLaunchInput {
    pub thread_id: String,
    pub agent: BoxLaunchAgent,
    pub box_: HostThreadBox,
    pub home: AccountHome,
    /// HOST path of the CLI's working directory.
    pub cwd: String,
    pub profile: Option<HostThreadProfile>,
    /// HOST path of the directory the CLI reads its config and writes its transcripts in (the account home; a Codex profile's prepared
    /// home). Default: `home.path`.
    pub config_root: Option<String>,
    /// The provider session this start resumes: its transcript is pushed into the box first.
    pub resume_session_ref: Option<String>,
    /// False for a short-lived helper (a fork's process, a probe): no config sync. [`Self::new`] sets true.
    pub sync: bool,
    pub signal: Option<AbortSignal>,
    /// One line of progress for the chat's log (an install, a sync).
    pub on_progress: Option<Rc<dyn Fn(&str)>>,
}
impl BoxLaunchInput {
    /// The required fields; synced, everything else absent.
    pub fn new(thread_id: impl Into<String>, agent: BoxLaunchAgent, box_: HostThreadBox, home: AccountHome, cwd: impl Into<String>) -> Self {
        Self {
            thread_id: thread_id.into(),
            agent,
            box_,
            home,
            cwd: cwd.into(),
            profile: None,
            config_root: None,
            resume_session_ref: None,
            sync: true,
            signal: None,
            on_progress: None,
        }
    }
}

rt::string_enum! {
    /// Who ends the registrations of [`BoxLaunch::bridge_mcp_servers`].
    pub enum BoxMcpBridgeOwner {
        /// They end with the launch ([`BoxLaunch::close`]).
        Launch = "launch",
        /// The caller ends them with [`BoxMcpBridgeResult::release`]: a shared server (OpenCode's) outlives the thread whose launch started
        /// it.
        Caller = "caller",
    }
}

/// The CLI configuration a launch's MCP servers came from. Derefs to its plan.
#[derive(Clone)]
pub struct BoxMcpBridgeResult {
    pub plan: McpBridgePlan,
    /// Names the owner switched to "Run in box" (for the adapter's in-box handling).
    pub run_in_box: IndexSet<String>,
    /// What [`Self::release`] runs.
    pub release: Rc<dyn Fn() -> LocalBoxFuture<'static, ()>>,
}
impl BoxMcpBridgeResult {
    /// Ends caller-owned registrations ([`BoxMcpBridgeOwner::Caller`]); a no-op for the launch's own.
    pub fn release(&self) -> LocalBoxFuture<'static, ()> {
        (self.release)()
    }
}
impl Deref for BoxMcpBridgeResult {
    type Target = McpBridgePlan;
    fn deref(&self) -> &McpBridgePlan {
        &self.plan
    }
}

/// What [`BoxLaunch::spawn`] starts: `command` and `cwd` are BOX paths, `env` is box-shaped.
#[derive(Clone, Debug, Default)]
pub struct BoxSpawnInput {
    pub command: String,
    pub args: Vec<String>,
    pub env: Env,
    pub env_unset: Vec<String>,
    pub cwd: String,
    pub kill_grace_ms: Option<i64>,
    /// Agent CLIs: the process survives a dropped link and reattaches. A short command does not.
    pub detached: bool,
}

/// Writes a grant into the login file a CLI reads in the box.
pub type BoxCredentialWriter = Rc<dyn Fn(AgentTokenGrant) -> LocalBoxFuture<'static, Result<()>>>;

/// `spawn_provider_child`'s shape.
pub type BoxSpawnFn = Rc<dyn Fn(SpawnProviderChildOptions) -> Result<Rc<ProviderChild>>>;

/// One CLI start in a box. Created by [`AgentHostBoxes::launch`]; the adapter closes it when the session ends ([`Self::close`]).
pub struct BoxLaunch {
    pub input: BoxLaunchInput,
    pub connection: Rc<dyn BoxConnection>,
    /// The box as the LIVE connection reports it (its sys and paths win over the persisted copy).
    pub box_: HostThreadBox,
    /// Absolute BOX path of the agent CLI.
    pub bin: String,
    /// The box's login PATH (before the tooling prepend).
    pub box_path: String,
    /// The managed account the CLI runs as ("" for OpenCode without one).
    pub account_id: String,
    /// The launch keeps its service alive; the service holds the launch only until [`Self::close`].
    host: Rc<AgentHostBoxesImpl>,
    this: Weak<BoxLaunch>,
    bridge_ids: RefCell<Vec<String>>,
    closed: Cell<bool>,
    credential_writer: RefCell<Option<BoxCredentialWriter>>,
    /// The tail of the launch's login work.
    credential_work: RefCell<Promise<Result<()>>>,
    /// The access token the login file in the box holds now, and when it was written. Never logged.
    credential_token: RefCell<Option<String>>,
    credential_written_at: Cell<i64>,
    /// An [`Self::adopt_host_login`] is queued and has not read the host's file yet.
    adopt_queued: Cell<bool>,
    /// The token [`Self::renew_rejected_login`] last asked the broker to replace.
    rejected_renewal: RefCell<Option<String>>,
    /// Cancels the armed mid-turn renewal of the login file, if any.
    cancel_credential_timer: RefCell<Option<Rc<dyn Fn()>>>,
}
impl BoxLaunch {
    pub fn thread_id(&self) -> &str {
        &self.input.thread_id
    }
    pub fn sys(&self) -> &BoxSysInfo {
        &self.box_.sys
    }
    pub fn paths(&self) -> &BoxPathMap {
        &self.box_.paths
    }
    /// A host path as the box knows it (identity on POSIX boxes).
    pub fn to_box(&self, host_path: &str) -> String {
        todo!()
    }
    /// The box env for a host-built env (`AdapterContext::build_env`).
    pub fn env(&self, host_env: &Env) -> BoxEnvResult {
        todo!()
    }
    /// The provider child, in the box.
    pub fn spawn(&self, input: BoxSpawnInput) -> BoxProviderChild {
        todo!()
    }
    /// A `spawn_provider_child`-shaped function for an adapter's short helpers (`--version`, a history worker): host paths and env are mapped,
    /// nothing is detached.
    pub fn spawn_fn(self: &Rc<Self>, env_unset: &[String]) -> BoxSpawnFn {
        todo!()
    }
    /// The Agent SDK's `spawn_claude_code_process` for this launch.
    pub fn claude_spawner(self: &Rc<Self>, stderr: Rc<dyn Fn(&str)>, env_unset: &[String]) -> SpawnClaudeCodeProcess {
        todo!()
    }
    /// `<bin> --version` in the box (first line), cached per box and binary.
    pub fn version(&self, env_unset: &[String]) -> Promise<Option<String>> {
        todo!()
    }
    /// A fresh access token for the launch's account (spec §7), never a refresh token. `min_valid_seconds` defaults to
    /// `BOX_TOKEN_MIN_VALID_SECONDS`, `signal` to the launch's. Claude's expiry is tracked for the restart-before-expiry policy.
    /// `rejected_access_token`: the token the CLI was refused with, which the broker renews instead of answering again. Fails with a
    /// [`BoxLaunchError`].
    pub async fn token(&self, min_valid_seconds: Option<i64>, signal: Option<&AbortSignal>, rejected_access_token: Option<&str>) -> Result<AgentTokenGrant> {
        todo!()
    }
    /// A login the CLI reads from a file in the box (Claude's refresh-token-free `.credentials.json`): written now from a fresh grant, and
    /// rewritten by [`Self::refresh_credentials`] whenever the token runs short, by [`Self::adopt_host_login`] whenever the account's login on
    /// this machine is renewed, and by [`Self::renew_rejected_login`] when the provider refuses it.
    pub async fn install_credentials(&self, write: BoxCredentialWriter) -> Result<()> {
        todo!()
    }
    /// The account's login on this machine changed. Renewing an account's login REVOKES its previous access token at once (the one the box's
    /// file holds, however long its expiry says it has left), whoever renews it: the daemon's refresher, the broker for another box, or a host
    /// CLI. So a token there that differs from the box's is fetched through the broker and written into the box right away. Coalesced: one
    /// queued look at a time.
    pub fn adopt_host_login(&self) -> Promise<Result<()>> {
        todo!()
    }
    /// The provider refused the box's token (a 401 the CLI reports while it retries): the broker is asked for a login other than that token
    /// and the file rewritten, so the CLI, which re-reads the file after a 401, retries with it. Once per refused token: a renewal that brings
    /// the same token back (the broker's refresh cooldown) is not asked again, and one that fails may be asked again by the next refusal. A
    /// refusal within `BOX_TOKEN_REFUSAL_GRACE_MS` of the file's rewrite is the previous token's: nothing is asked, so a token that just
    /// replaced a revoked one is not renewed (and revoked) in turn.
    pub fn renew_rejected_login(&self) -> Promise<Result<()>> {
        todo!()
    }
    /// Rewrite the login file when the token has less than the restart margin left (`token_policy.rs`): before a turn, after one, and from the
    /// renewal timer mid-turn. Serialized; a failure while the old token is still good is logged, not returned (the turn goes ahead on it), and
    /// one with the token already expired fails the turn.
    pub fn refresh_credentials(&self) -> Promise<Result<()>> {
        todo!()
    }
    /// The account's login file on this machine; `None` when there is none.
    pub async fn host_login(&self) -> Result<Option<String>> {
        todo!()
    }
    /// Write `content` into the box at `host_path`'s mapped path (parents created, `mode` default 0o600); answers the box path.
    pub async fn write_file(&self, host_path: &str, content: BoxFileData, mode: Option<i64>) -> Result<String> {
        todo!()
    }
    /// Copy a host file (an attachment) into the box at the same (mapped) path; answers the box path.
    pub async fn copy_in(&self, host_path: &str) -> Result<String> {
        todo!()
    }
    /// The adapter context a box session resolves attachments through: each one a turn names is copied into the box at its own (mapped) path
    /// before the turn, and named by that box path; the attachments dir is the box's too.
    pub fn adapter_context(self: &Rc<Self>, context: &AdapterContext) -> AdapterContext {
        todo!()
    }
    /// Create directories in the box (mapped), owned by its working user.
    pub async fn ensure_dirs(&self, host_paths: &[String]) -> Result<()> {
        todo!()
    }
    /// The server names the owner switched to "Run in box" for this agent (Agent config, and the chat's profile).
    pub async fn run_in_box_names(&self) -> IndexSet<String> {
        todo!()
    }
    /// Plan the launch's MCP servers (`mcp_plan.rs`) and register every bridged one, so the box's `orq-agent mcp-bridge <serverId>` reaches the
    /// real server here. The adapter writes the plan into its CLI's config.
    pub async fn bridge_mcp_servers(&self, servers: &[McpServerSpec], owner: BoxMcpBridgeOwner) -> Result<BoxMcpBridgeResult> {
        todo!()
    }
    /// Bridge one HTTP endpoint on this machine (Orquester's own session-tool endpoint) into the box: its credential stays here, in the
    /// bridge's request headers, and the box's CLI runs `orq-agent mcp-bridge <serverId>` as a stdio server. No box port, no Host-header
    /// exception.
    pub async fn bridge_http(&self, name: &str, url: &str, headers: IndexMap<String, String>) -> Result<McpBridgeArgv> {
        todo!()
    }
    /// The Grok `auth_provider_command` for this launch's account (`orq-agent token grok`, spec §7).
    pub fn grok_auth_command(&self) -> String {
        todo!()
    }
    /// Sync the profile's prepared dir into the box again: a launch file was rendered in it on this machine after [`AgentHostBoxes::launch`]
    /// synced it (Grok's `config.toml`, whose plugin list needs `grok inspect` in the box first). A no-op for a Global thread.
    pub async fn sync_profile(&self) -> Result<()> {
        todo!()
    }
    /// The session ended: its bridge registrations go, and so does its token tracking. Idempotent; starts at once and never fails.
    pub fn close(&self) -> Promise<()> {
        todo!()
    }
}

/// What a box thread's turn end hands [`AgentHostBoxes::turn_ended`] (the orchestrator's hook).
#[derive(Clone, Debug)]
pub struct BoxTurnEnd {
    pub thread_id: String,
    pub adapter: AgentAdapterId,
    pub cwd: String,
    pub box_: HostThreadBox,
    pub profile: Option<HostThreadProfile>,
    pub launch_env: Option<IndexMap<String, String>>,
    pub home_path: Option<String>,
    /// `Value::Null` for none.
    pub resume_cursor: Value,
}

/// What a box thread's live turn start hands [`AgentHostBoxes::turn_started`].
#[derive(Clone, Debug)]
pub struct BoxTurnStart {
    pub thread_id: String,
    pub box_: HostThreadBox,
}

/// The host's box service, used as `Rc<dyn AgentHostBoxes>`. A call that answers a [`Promise`] has started when it returns, and runs to its end
/// whether or not the promise is awaited.
pub trait AgentHostBoxes {
    /// Prepare one CLI start in a box. Fails with a [`BoxLaunchError`] the chat shows.
    fn launch(&self, input: BoxLaunchInput) -> Promise<Result<Rc<BoxLaunch>>>;
    /// The orchestrator's `on_turn_ended` for a box thread: mirror the transcript, close the change set, and renew a login file that runs short
    /// (Claude).
    fn turn_ended(&self, input: BoxTurnEnd);
    /// The orchestrator's `on_turn_started` for a box thread: mark the turn in the daemon's config sync, so the box changes it makes become its
    /// change set (spec §8.3).
    fn turn_started(&self, input: BoxTurnStart);
    /// The checkpoint service's git runner for a box project's repository.
    fn git_runner(&self, box_: &HostThreadBox) -> Promise<Result<Rc<dyn GitRunner>>>;
}

/// Reads and watches the accounts' login files on this machine: TS `Pick<CredentialFiles, "read" | "watch">`. Every
/// `Rc<dyn CredentialFiles>` is one.
#[async_trait(?Send)]
pub trait BoxLoginFiles {
    /// The file's text, or `None` when it does not exist.
    async fn read(&self, path: &str) -> Result<Option<String>>;
    /// Calls `on_change` whenever `path` is created, rewritten or replaced, until the subscription's `off()`.
    fn watch(&self, path: &str, on_change: Rc<dyn Fn()>) -> Subscription;
}
#[async_trait(?Send)]
impl BoxLoginFiles for Rc<dyn CredentialFiles> {
    async fn read(&self, path: &str) -> Result<Option<String>> {
        CredentialFiles::read(&**self, path).await
    }
    fn watch(&self, path: &str, on_change: Rc<dyn Fn()>) -> Subscription {
        CredentialFiles::watch(&**self, path, on_change)
    }
}

/// Run a callback after a delay in ms; answers its cancel.
pub type BoxSchedule = Rc<dyn Fn(Box<dyn FnOnce()>, i64) -> Rc<dyn Fn()>>;

/// What [`create_agent_host_boxes`] is built from.
#[derive(Clone)]
pub struct AgentHostBoxesOptions {
    pub appdir: String,
    /// `connect_box_relay` (production) or a test double; `None`: box threads fail with a clear message.
    pub connector: Option<BoxConnector>,
    pub tokens: Rc<dyn BoxTokenSource>,
    pub sync: Rc<dyn BoxSyncClient>,
    pub logger: Rc<dyn AdapterLogger>,
    /// Default the real clock.
    pub now: Option<Rc<dyn Fn() -> i64>>,
    /// Default `rt::time::set_timeout`, unref'd. Tests: a manual clock.
    pub schedule: Option<BoxSchedule>,
    /// Default `BOX_CONNECT_DEADLINE_MS`.
    pub connect_timeout_ms: Option<i64>,
    /// Install commands by agent instead of the registry's (tests: a stand-in CLI, no network).
    pub install_commands: Option<IndexMap<AgentAdapterId, String>>,
    /// Default: the file system, for the accounts under `agent_accounts_dir(appdir)`.
    pub login_files: Option<Rc<dyn BoxLoginFiles>>,
}
impl AgentHostBoxesOptions {
    /// The required fields; every default.
    pub fn new(
        appdir: impl Into<String>,
        connector: Option<BoxConnector>,
        tokens: Rc<dyn BoxTokenSource>,
        sync: Rc<dyn BoxSyncClient>,
        logger: Rc<dyn AdapterLogger>,
    ) -> Self {
        Self {
            appdir: appdir.into(),
            connector,
            tokens,
            sync,
            logger,
            now: None,
            schedule: None,
            connect_timeout_ms: None,
            install_commands: None,
            login_files: None,
        }
    }
}

/// The session ref a resume cursor names, per adapter (Claude `resume`, Codex `threadId`, Grok/OpenCode `sessionId`).
pub fn box_session_ref_of(adapter: AgentAdapterId, cursor: &Value) -> Option<String> {
    let key = match adapter {
        AgentAdapterId::Claude => "resume",
        AgentAdapterId::Codex => "threadId",
        _ => "sessionId",
    };
    cursor.get(key).and_then(Value::as_str).filter(|value| !value.is_empty()).map(str::to_owned)
}

/// What [`box_config_root_of`] reads.
#[derive(Clone, Copy, Debug)]
pub struct BoxConfigRootInput<'a> {
    pub adapter: AgentAdapterId,
    pub home_path: Option<&'a str>,
    pub launch_env: Option<&'a IndexMap<String, String>>,
    pub profile: Option<&'a HostThreadProfile>,
}

/// The directory a box thread's CLI reads its config and writes its transcripts in (host path).
pub fn box_config_root_of(input: BoxConfigRootInput<'_>) -> Option<String> {
    // A Codex profile chat runs with CODEX_HOME = its prepared home (`adapters/codex/profile.rs`).
    if input.adapter == AgentAdapterId::Codex
        && let Some(profile) = input.profile
    {
        return Some(profile.prepared_dir.clone());
    }
    let from_env = input.launch_env.and_then(|env| env.get(account_home_env_var(input.adapter)));
    from_env.map(String::as_str).or(input.home_path).map(str::to_owned)
}

/// The shared state behind [`create_agent_host_boxes`].
struct AgentHostBoxesImpl {
    this: Weak<AgentHostBoxesImpl>,
    options: AgentHostBoxesOptions,
    tracker: BoxTokenTracker,
    pool: BoxConnectionPool,
}

/// The one box service of a host process.
pub fn create_agent_host_boxes(options: AgentHostBoxesOptions) -> Rc<dyn AgentHostBoxes> {
    todo!()
}

/// The context's box support (`context.boxes`), or the error a box thread's start fails with without it.
pub fn require_boxes(boxes: Option<&Rc<dyn AgentHostBoxes>>) -> Result<Rc<dyn AgentHostBoxes>> {
    boxes.cloned().ok_or_else(|| {
        BoxLaunchError::new(
            BoxLaunchErrorCode::BoxUnavailable,
            "This chat's project runs in a box, and this agent host cannot start agents in boxes. It picks that up when it restarts after the next Orquester update.",
        )
        .into()
    })
}
