//! Port of apps/daemon/src/agent-host/boxes/index.ts
//!
//! Agent host: agent CLIs in boxes.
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

use self::box_env::{BoxEnvResult, BuildBoxProviderEnvInput, build_box_provider_env};
use self::claude_process::{BoxClaudeSpawnOptions, box_claude_spawner};
use self::connections::{BoxConnectionPool, WaitBoxConnectedOptions};
use self::daemon_client::{BoxDaemonCallError, BoxSyncClient, BoxTokenSource};
use self::token_policy::{
    BOX_TOKEN_MIN_VALID_SECONDS, BOX_TOKEN_REFUSAL_GRACE_MS, BOX_TOKEN_RENEW_MAX_DELAY_MS, BOX_TOKEN_RENEW_RETRY_MS, BoxTokenTracker,
};
use super::adapter::{AdapterContext, AdapterLogger};
use async_trait::async_trait;
use claude_sdk::SpawnClaudeCodeProcess;
use indexmap::{IndexMap, IndexSet};
use orq_agent_host_orchestration_1::agent_host::boxes::box_tools::{
    BoxAgentCli, EnsureBoxAgentCliInput, ProbeBoxVersionInput, box_login_path, ensure_box_agent_cli, probe_box_version,
};
use orq_agent_host_orchestration_1::agent_host::boxes::errors::{BoxLaunchErrorCode, describe_box_failure, is_link_drop};
use orq_agent_host_orchestration_1::agent_host::boxes::launch_info::map_host_value;
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_bridge_registry::{
    MCP_BRIDGE_ENTRY_VERSION, McpBridgeEntry, McpBridgeHttpTarget, McpBridgeHttpTransport, McpBridgeTarget, clear_mcp_bridge_entries,
    new_mcp_bridge_server_id, remove_mcp_bridge_entries, write_mcp_bridge_entry,
};
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_plan::{
    McpBridgeArgv, McpBridgePlan, McpServerSpec, PlanMcpBridgesInput, mcp_bridge_argv, plan_mcp_bridges,
};
use orq_agent_host_orchestration_1::agent_host::boxes::remote_child::{BoxProviderChild, SpawnBoxChildOptions, spawn_box_child};
use orq_agent_host_orchestration_1::agent_host::checkpoints::box_git::{BoxGitRunnerInput, create_box_git_runner};
use orq_agent_host_orchestration_1::agent_host::checkpoints::git::GitRunner;
use orq_agent_host_session_tools_1::agent_host::support::spawn::{ProviderChild, SpawnProviderChildOptions};
use orq_agent_host_support_1::agent_host::host_protocol::{BoxTokenRequest, HostThreadBox, HostThreadProfile};
use orq_agent_host_support_2::agent_host::support::env::account_home_env_var;
use orq_api_5::api_pkg::{
    BoxAgentEnsurePathsParams, BoxDetachSpec, BoxDetachedProcInfo, BoxNoParams, BoxOs, BoxPathMap, BoxProcReleaseParams, BoxProcSignalParams,
    BoxSysInfo, box_methods,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{AccountHome, AccountHomeKind, AgentAdapterId};
use orq_boxes_1::boxes::contracts::{
    AgentTokenGrant, BoxAgentId, BoxConnection, BoxConnectionExt, BoxFileData, BoxProcessExt, BoxSyncAgent, BoxSyncScope, BoxTranscriptRequest,
    BoxWriteFileOptions,
};
use orq_boxes_github_1::boxes::broker::credentials::{CredentialFiles, credential_path, grant_from_credentials, node_credential_files};
use orq_config_3::config_pkg::{agent_accounts_dir, box_mcp_settings_path, run_in_box_server_names, session_profile_dir};
use rt::abort::AbortSignal;
use rt::events::Subscription;
use rt::process::SIGKILL;
use rt::time::set_timeout;
use rt::{Deferred, Env, Error, LocalBoxFuture, Promise, Result, date, fs, json, num, path, str16};
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::rc::Rc;

pub use self::connections::BoxConnector;
pub use orq_agent_host_orchestration_1::agent_host::boxes::errors::BoxLaunchError;

/// How long a SIGKILLed leftover CLI may take to be reported gone before the start fails.
const LEFTOVER_STOP_DEADLINE_MS: i64 = 15_000;

/// The agents that run in a box: TS `TokenAgent | "opencode"`. Claude, Codex and Grok take a brokered token; OpenCode uses API-key providers.
pub type BoxLaunchAgent = BoxSyncAgent;

/// The agents whose box launches take a brokered token: TS `isTokenAgent`.
fn token_agent(agent: BoxLaunchAgent) -> Option<BoxAgentId> {
    match agent {
        BoxLaunchAgent::Claude => Some(BoxAgentId::Claude),
        BoxLaunchAgent::Codex => Some(BoxAgentId::Codex),
        BoxLaunchAgent::Grok => Some(BoxAgentId::Grok),
        BoxLaunchAgent::Opencode => None,
    }
}

fn adapter_of(agent: BoxLaunchAgent) -> AgentAdapterId {
    match agent {
        BoxLaunchAgent::Claude => AgentAdapterId::Claude,
        BoxLaunchAgent::Codex => AgentAdapterId::Codex,
        BoxLaunchAgent::Grok => AgentAdapterId::Grok,
        BoxLaunchAgent::Opencode => AgentAdapterId::Opencode,
    }
}

/// `void promise.catch((error) => logger.warn(message, error))`.
fn warn_on_failure(logger: &Rc<dyn AdapterLogger>, promise: Promise<Result<()>>, message: String) {
    let logger = logger.clone();
    rt::spawn(async move {
        if let Err(error) = promise.await {
            logger.warn(&message, Some((&error).into()));
        }
    })
    .detach();
}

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
    /// HOST paths of further config directories the CLI loads beside `config_root`: synced, never holding transcripts.
    pub extra_config_roots: Vec<String>,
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
            extra_config_roots: vec![],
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
        map_host_value(&self.box_.paths, host_path)
    }
    /// The box env for a host-built env (`AdapterContext::build_env`).
    pub fn env(&self, host_env: &Env) -> BoxEnvResult {
        build_box_provider_env(BuildBoxProviderEnvInput {
            host_env,
            adapter: adapter_of(self.input.agent),
            box_: &self.box_,
            box_path: &self.box_path,
        })
    }
    /// Logs one line about the child of a launch.
    fn on_notice(&self) -> Rc<dyn Fn(&str)> {
        let (logger, box_id, thread_id) = (self.host.logger.clone(), self.box_.box_id.clone(), self.input.thread_id.clone());
        Rc::new(move |message| logger.info(&format!("box {box_id}: {message}"), Some(json!({ "threadId": thread_id }).into())))
    }
    /// The provider child, in the box.
    pub fn spawn(&self, input: BoxSpawnInput) -> BoxProviderChild {
        spawn_box_child(SpawnBoxChildOptions {
            env: input.env,
            env_unset: input.env_unset,
            kill_grace_ms: input.kill_grace_ms,
            detach: input.detached.then(|| BoxDetachSpec { proc_id: self.host.new_proc_id(&self.input), buffer_bytes: None }),
            on_notice: Some(self.on_notice()),
            ..SpawnBoxChildOptions::new(self.connection.clone(), input.command, input.args, input.cwd)
        })
    }
    /// A `spawn_provider_child`-shaped function for an adapter's short helpers (`--version`, a history worker): host paths and env are mapped,
    /// nothing is detached.
    pub fn spawn_fn(self: &Rc<Self>, env_unset: &[String]) -> BoxSpawnFn {
        let (this, env_unset) = (self.clone(), env_unset.to_vec());
        Rc::new(move |input| {
            let child = this.spawn(BoxSpawnInput {
                command: this.to_box(&input.command),
                args: input.args,
                env: input.env,
                env_unset: env_unset.clone(),
                cwd: this.to_box(&input.cwd),
                kill_grace_ms: input.kill_grace_ms,
                detached: false,
            });
            Ok(child.into())
        })
    }
    /// The Agent SDK's `spawn_claude_code_process` for this launch.
    pub fn claude_spawner(self: &Rc<Self>, stderr: Rc<dyn Fn(&str)>, env_unset: &[String]) -> SpawnClaudeCodeProcess {
        let this = self.clone();
        box_claude_spawner(BoxClaudeSpawnOptions {
            stderr: Some(stderr),
            env_unset: env_unset.to_vec(),
            on_notice: Some(self.on_notice()),
            ..BoxClaudeSpawnOptions::new(self.connection.clone(), Rc::new(move || this.host.new_proc_id(&this.input)))
        })
    }
    /// `<bin> --version` in the box (first line), cached per box and binary.
    pub fn version(&self, env_unset: &[String]) -> Promise<Option<String>> {
        let (connection, bin) = (self.connection.clone(), self.bin.clone());
        let (env, env_unset) = (Env::from([("PATH".to_owned(), self.box_path.clone())]), env_unset.to_vec());
        self.host.cached_version(&self.connection, &self.bin, async move {
            probe_box_version(&connection, ProbeBoxVersionInput { bin, env, env_unset }).await
        })
    }
    /// The error for a CLI below its minimum version, which is asked again on the next start: it may be updated in place.
    pub fn version_refused(&self, message: impl Into<String>) -> BoxLaunchError {
        self.host.forget_version(&self.connection, &self.bin);
        BoxLaunchError::new(BoxLaunchErrorCode::BoxCliVersion, message)
    }
    /// A fresh access token for the launch's account, never a refresh token. `min_valid_seconds` defaults to
    /// `BOX_TOKEN_MIN_VALID_SECONDS`, `signal` to the launch's. Claude's expiry is tracked for the restart-before-expiry policy.
    /// `rejected_access_token`: the token the CLI was refused with, which the broker renews instead of answering again. Fails with a
    /// [`BoxLaunchError`].
    pub async fn token(
        &self,
        min_valid_seconds: Option<i64>,
        signal: Option<&AbortSignal>,
        rejected_access_token: Option<&str>,
    ) -> Result<AgentTokenGrant> {
        let Some(agent) = token_agent(self.input.agent) else {
            return Err(BoxLaunchError::new(BoxLaunchErrorCode::BoxUnsupported, "This agent does not use Orquester-managed logins in a box.").into());
        };
        let request = BoxTokenRequest {
            box_id: self.box_.box_id.clone(),
            agent,
            account_id: self.account_id.clone(),
            min_valid_seconds: Some(min_valid_seconds.unwrap_or(BOX_TOKEN_MIN_VALID_SECONDS)),
            rejected_access_token: rejected_access_token.map(str::to_owned),
        };
        let grant = self.host.tokens.get_token(&request, signal.or(self.input.signal.as_ref())).await.map_err(|error| {
            let message = if error.is::<BoxDaemonCallError>() { error.message().to_owned() } else { describe_box_failure(&error) };
            BoxLaunchError::new(
                BoxLaunchErrorCode::BoxTokenUnavailable,
                format!("Orquester could not hand the box a login for this account: {message}"),
            )
        })?;
        if agent == BoxAgentId::Claude {
            self.host.tracker.note(&self.input.thread_id, grant.expires_at);
        }
        Ok(grant)
    }
    /// A login the CLI reads from a file in the box (Claude's refresh-token-free `.credentials.json`): written now from a fresh grant, and
    /// rewritten by [`Self::refresh_credentials`] whenever the token runs short, by [`Self::adopt_host_login`] whenever the account's login on
    /// this machine is renewed, and by [`Self::renew_rejected_login`] when the provider refuses it.
    pub async fn install_credentials(self: &Rc<Self>, write: BoxCredentialWriter) -> Result<()> {
        let grant = self.token(None, None, None).await?;
        write(grant.clone()).await?;
        self.note_written(&grant);
        self.credential_writer.replace(Some(write));
        let thread_id = &self.input.thread_id;
        self.host.credential_launches.borrow_mut().insert(thread_id.clone(), self.clone());
        self.arm_credential_timer();
        // Watched from now on; the one look right after covers a renewal since the grant above.
        self.host.watch_host_login(self);
        let message = format!("box {}: could not compare the login of {thread_id} with this machine's", self.box_.box_id);
        warn_on_failure(&self.host.logger, self.adopt_host_login(), message);
        Ok(())
    }
    /// The box's login file holds `grant` now.
    fn note_written(&self, grant: &AgentTokenGrant) {
        self.credential_token.replace(Some(grant.access_token.clone()));
        self.credential_written_at.set((self.host.now)());
    }
    /// Write `grant` into the box's login file and track it as the file's token.
    async fn write_grant(self: &Rc<Self>, write: &BoxCredentialWriter, grant: AgentTokenGrant) -> Result<()> {
        write(grant.clone()).await?;
        self.note_written(&grant);
        self.arm_credential_timer();
        Ok(())
    }
    /// Run `job` after the launch's earlier login work, never before this returns; a failure is the caller's, not the chain's.
    fn queue_credential_work(&self, job: impl Future<Output = Result<()>> + 'static) -> Promise<Result<()>> {
        let earlier = self.credential_work();
        let work = rt::spawn(async move {
            rt::promise::tick().await;
            let _ = earlier.await;
            job.await
        });
        let done = work.clone();
        self.credential_work.replace(rt::spawn(async move {
            let _ = done.await;
            Ok(())
        }));
        work
    }
    /// The tail of the login work: it never fails.
    fn credential_work(&self) -> Promise<Result<()>> {
        self.credential_work.borrow().clone()
    }
    /// The account's login on this machine changed. Renewing an account's login REVOKES its previous access token at once (the one the box's
    /// file holds, however long its expiry says it has left), whoever renews it: the daemon's refresher, the broker for another box, or a host
    /// CLI. So a token there that differs from the box's is fetched through the broker and written into the box right away. Coalesced: one
    /// queued look at a time.
    pub fn adopt_host_login(self: &Rc<Self>) -> Promise<Result<()>> {
        if self.credential_writer.borrow().is_none() || self.closed.get() || self.adopt_queued.get() {
            return self.credential_work();
        }
        self.adopt_queued.set(true);
        let this = self.clone();
        self.queue_credential_work(async move {
            this.adopt_queued.set(false);
            let writer = this.credential_writer.borrow().clone();
            let Some(write) = writer.filter(|_| !this.closed.get()) else { return Ok(()) };
            let host_token = this.host.host_login_token(&this).await?;
            // An unreadable file is one being rewritten: its last write brings another look.
            if host_token.is_none() || host_token == *this.credential_token.borrow() {
                return Ok(());
            }
            let grant = this.token(None, None, None).await?;
            if this.credential_token.borrow().as_ref() != Some(&grant.access_token) {
                this.write_grant(&write, grant).await?;
            }
            Ok(())
        })
    }
    /// The provider refused the box's token (a 401 the CLI reports while it retries): the broker is asked for a login other than that token
    /// and the file rewritten, so the CLI, which re-reads the file after a 401, retries with it. Once per refused token: a renewal that brings
    /// the same token back (the broker's refresh cooldown) is not asked again, and one that fails may be asked again by the next refusal. A
    /// refusal within `BOX_TOKEN_REFUSAL_GRACE_MS` of the file's rewrite is the previous token's: nothing is asked, so a token that just
    /// replaced a revoked one is not renewed (and revoked) in turn.
    pub fn renew_rejected_login(self: &Rc<Self>) -> Promise<Result<()>> {
        let (writer, token) = (self.credential_writer.borrow().clone(), self.credential_token.borrow().clone());
        let (Some(write), Some(rejected)) = (writer, token) else { return self.credential_work() };
        if self.closed.get() || self.rejected_renewal.borrow().as_ref() == Some(&rejected) {
            return self.credential_work();
        }
        if (self.host.now)() - self.credential_written_at.get() < BOX_TOKEN_REFUSAL_GRACE_MS {
            return self.credential_work();
        }
        self.rejected_renewal.replace(Some(rejected.clone()));
        let this = self.clone();
        self.queue_credential_work(async move {
            // Replaced meanwhile (a renewal of the host's login landed first): nothing left to renew.
            if this.closed.get() || this.credential_token.borrow().as_ref() != Some(&rejected) {
                return Ok(());
            }
            let renewal = async {
                let grant = this.token(Some(BOX_TOKEN_MIN_VALID_SECONDS), None, Some(&rejected)).await?;
                if grant.access_token != rejected {
                    this.write_grant(&write, grant).await?;
                }
                Ok(())
            };
            let renewed = renewal.await;
            if renewed.is_err() {
                this.rejected_renewal.borrow_mut().take_if(|asked| *asked == rejected);
            }
            renewed
        })
    }
    /// The mid-turn renewal: a timer armed for the moment the token turns stale, so a turn that runs past it (a long one, or one that started
    /// just before) gets a fresh login file too; the between-turn renewals alone left such a turn to a 401. Each firing renews (or finds a
    /// between-turn renewal already did) and re-arms for the token then current; a renewal that did not land is retried a minute later. Never
    /// keeps the host alive; ends with [`Self::close`].
    fn arm_credential_timer(self: &Rc<Self>) {
        self.cancel_credential_timer();
        if self.closed.get() || self.credential_writer.borrow().is_none() {
            return;
        }
        let Some(until) = self.host.tracker.ms_until_stale(&self.input.thread_id) else { return };
        let delay = if until < 0 { BOX_TOKEN_RENEW_RETRY_MS } else { until + 1 }.min(BOX_TOKEN_RENEW_MAX_DELAY_MS);
        let this = self.clone();
        let fire = move || {
            this.cancel_credential_timer.take();
            rt::spawn(async move {
                if let Err(error) = this.refresh_credentials().await {
                    let message = format!("box {}: the login of {} could not be renewed during its turn", this.box_.box_id, this.input.thread_id);
                    this.host.logger.warn(&message, Some((&error).into()));
                }
                if this.cancel_credential_timer.borrow().is_none() {
                    this.arm_credential_timer();
                }
            })
            .detach();
        };
        let cancel = (self.host.schedule)(Box::new(fire), delay);
        self.cancel_credential_timer.replace(Some(cancel));
    }
    fn cancel_credential_timer(&self) {
        let armed = self.cancel_credential_timer.take();
        if let Some(cancel) = armed {
            cancel();
        }
    }
    /// Rewrite the login file when the token has less than the restart margin left (`token_policy.rs`): before a turn, after one, and from the
    /// renewal timer mid-turn. Serialized; a failure while the old token is still good is logged, not returned (the turn goes ahead on it), and
    /// one with the token already expired fails the turn.
    pub fn refresh_credentials(self: &Rc<Self>) -> Promise<Result<()>> {
        let writer = self.credential_writer.borrow().clone();
        let stale = |launch: &Self| !launch.closed.get() && launch.host.tracker.stale(&launch.input.thread_id);
        let Some(write) = writer.filter(|_| stale(self)) else { return self.credential_work() };
        let this = self.clone();
        self.queue_credential_work(async move {
            if !stale(&this) {
                return Ok(());
            }
            let renewal = async { this.write_grant(&write, this.token(None, None, None).await?).await };
            let Err(error) = renewal.await else { return Ok(()) };
            let thread_id = &this.input.thread_id;
            if this.host.tracker.remaining_ms(thread_id).is_some_and(|remaining| remaining <= 0) {
                return Err(error);
            }
            let message = format!("box {}: could not renew the login of {thread_id}; it keeps the current one", this.box_.box_id);
            this.host.logger.warn(&message, Some((&error).into()));
            Ok(())
        })
    }
    /// The account's login file on this machine; `None` when there is none.
    pub async fn host_login(&self) -> Result<Option<String>> {
        self.host.host_login_text(self).await
    }
    /// Write `content` into the box at `host_path`'s mapped path (parents created, `mode` default 0o600); answers the box path.
    pub async fn write_file(&self, host_path: &str, content: BoxFileData, mode: Option<i64>) -> Result<String> {
        let target = self.to_box(host_path);
        let options = BoxWriteFileOptions { mode: Some(mode.unwrap_or(0o600)), mkdirs: Some(true) };
        self.connection.write_file(&target, content, options).await?;
        Ok(target)
    }
    /// Copy a host file (an attachment) into the box at the same (mapped) path; answers the box path.
    pub async fn copy_in(&self, host_path: &str) -> Result<String> {
        let source = fs::create_read_stream(host_path, Default::default());
        self.write_file(host_path, BoxFileData::Stream((*source).clone()), None).await
    }
    /// The adapter context a box session resolves attachments through: each one a turn names is copied into the box at its own (mapped) path
    /// before the turn, and named by that box path; the attachments dir is the box's too.
    pub fn adapter_context(self: &Rc<Self>, context: &AdapterContext) -> AdapterContext {
        let (launch, resolve) = (self.clone(), context.resolve_attachment_path.clone());
        let (this, attachments_dir) = (self.clone(), context.attachments_dir.clone());
        AdapterContext {
            resolve_attachment_path: Rc::new(move |thread_id, attachment_id| {
                let (launch, host_path) = (launch.clone(), resolve(thread_id, attachment_id));
                Box::pin(async move { launch.copy_in(&host_path.await?).await })
            }),
            attachments_dir: Rc::new(move |thread_id| this.to_box(&attachments_dir(thread_id))),
            ..context.clone()
        }
    }
    /// Create directories in the box (mapped), owned by its working user.
    pub async fn ensure_dirs(&self, host_paths: &[String]) -> Result<()> {
        if host_paths.is_empty() {
            return Ok(());
        }
        let paths = host_paths.iter().map(|path| self.to_box(path)).collect();
        self.connection.request(box_methods::AgentEnsurePaths, BoxAgentEnsurePathsParams { paths }, Default::default()).await
    }
    /// Plan the launch's MCP servers (`mcp_plan.rs`) and register every bridged one, so the box's `orq-agent mcp-bridge <serverId>` reaches the
    /// real server here. The adapter writes the plan into its CLI's config.
    pub async fn bridge_mcp_servers(&self, servers: &[McpServerSpec], owner: BoxMcpBridgeOwner) -> Result<BoxMcpBridgeResult> {
        let run_in_box = self.host.run_in_box_names(self.input.agent, self.input.profile.as_ref()).await;
        let plan = plan_mcp_bridges(servers, PlanMcpBridgesInput { run_in_box: &run_in_box, sys: self.sys() });
        let release: Rc<dyn Fn() -> LocalBoxFuture<'static, ()>> = match owner {
            BoxMcpBridgeOwner::Launch => Rc::new(|| Box::pin(async {})),
            BoxMcpBridgeOwner::Caller => {
                let ids: Rc<[String]> = plan.bridged.iter().map(|server| server.server_id.clone()).collect();
                let (appdir, box_id) = (self.host.appdir.clone(), self.box_.box_id.clone());
                Rc::new(move || {
                    let (appdir, box_id, ids) = (appdir.clone(), box_id.clone(), ids.clone());
                    Box::pin(rt::spawn(async move {
                        let _ = remove_mcp_bridge_entries(&appdir, &box_id, &ids).await;
                    }))
                })
            }
        };
        for server in &plan.bridged {
            if let Err(error) = self.register(&server.name, &server.server_id, server.target.clone(), owner).await {
                release().await;
                return Err(error);
            }
        }
        Ok(BoxMcpBridgeResult { plan, release })
    }
    /// Bridge one HTTP endpoint on this machine (Orquester's own session-tool endpoint) into the box: its credential stays here, in the
    /// bridge's request headers, and the box's CLI runs `orq-agent mcp-bridge <serverId>` as a stdio server. No box port, no Host-header
    /// exception.
    pub async fn bridge_http(&self, name: &str, url: &str, headers: IndexMap<String, String>) -> Result<McpBridgeArgv> {
        let server_id = new_mcp_bridge_server_id();
        let target = McpBridgeTarget::Http(McpBridgeHttpTarget { transport: McpBridgeHttpTransport::Http, url: url.to_owned(), headers });
        self.register(name, &server_id, target, BoxMcpBridgeOwner::Launch).await?;
        Ok(mcp_bridge_argv(self.sys(), &server_id))
    }
    async fn register(&self, name: &str, server_id: &str, target: McpBridgeTarget, owner: BoxMcpBridgeOwner) -> Result<()> {
        let owned = owner == BoxMcpBridgeOwner::Launch;
        let ended = || Err(BoxLaunchError::new(BoxLaunchErrorCode::BoxUnavailable, "This box launch has already ended.").into());
        if self.closed.get() && owned {
            return ended();
        }
        let entry = McpBridgeEntry {
            version: MCP_BRIDGE_ENTRY_VERSION,
            box_id: self.box_.box_id.clone(),
            server_id: server_id.to_owned(),
            name: name.to_owned(),
            thread_id: self.input.thread_id.clone(),
            target,
            created_at: date::iso((self.host.now)()),
        };
        write_mcp_bridge_entry(&self.host.appdir, &entry).await?;
        if !owned {
            return Ok(());
        }
        if self.closed.get() {
            // Closed during the write: `close` did not know this entry.
            remove_mcp_bridge_entries(&self.host.appdir, &self.box_.box_id, &[server_id.to_owned()]).await?;
            return ended();
        }
        self.bridge_ids.borrow_mut().push(server_id.to_owned());
        Ok(())
    }
    /// The Grok `auth_provider_command` for this launch's account (`orq-agent token grok`).
    pub fn grok_auth_command(&self) -> String {
        let agent_path = &self.sys().agent_path;
        let quoted = if self.sys().os == BoxOs::Win32 {
            format!("\"{}\"", agent_path.replace('"', ""))
        } else {
            format!("'{}'", agent_path.replace('\'', "'\\''"))
        };
        let account = rt::re!(r"[^A-Za-z0-9._-]", "g").replace(&self.account_id, "");
        format!("{quoted} token grok --account {account}")
    }
    /// Sync the profile's prepared dir into the box again: a launch file was rendered in it on this machine after [`AgentHostBoxes::launch`]
    /// synced it (Grok's `config.toml`, whose plugin list needs `grok inspect` in the box first). A no-op for a Global thread.
    pub async fn sync_profile(&self) -> Result<()> {
        let prepared_dir = self.input.profile.as_ref().map(|profile| &profile.prepared_dir);
        let Some(prepared_dir) = prepared_dir.filter(|dir| !dir.is_empty()) else { return Ok(()) };
        let scope = BoxSyncScope { agent: self.input.agent, config_roots: vec![prepared_dir.clone()], thread_id: Some(self.input.thread_id.clone()) };
        self.host.sync.ensure_synced(&self.box_.box_id, &scope, self.input.signal.as_ref()).await.map_err(|error| sync_failed(&error).into())
    }
    /// The session ended: its bridge registrations go, and so does its token tracking. Idempotent; starts at once and never fails.
    pub fn close(self: &Rc<Self>) -> Promise<()> {
        if self.closed.replace(true) {
            return Promise::resolved(());
        }
        self.cancel_credential_timer();
        let thread_id = &self.input.thread_id;
        self.host.tracker.forget(thread_id);
        self.host.credential_launches.borrow_mut().retain(|id, launch| id != thread_id || !Rc::ptr_eq(launch, self));
        self.host.unwatch_host_login(self);
        let (this, ids) = (self.clone(), self.bridge_ids.take());
        rt::spawn(async move {
            let box_id = &this.box_.box_id;
            if let Err(error) = remove_mcp_bridge_entries(&this.host.appdir, box_id, &ids).await {
                this.host.logger.warn(&format!("box {box_id}: could not remove the session's MCP bridge entries"), Some((&error).into()));
            }
        })
    }
}

/// What a launch fails with when the box cannot be synced.
fn sync_failed(error: &Error) -> BoxLaunchError {
    let failure = describe_box_failure(error);
    BoxLaunchError::new(
        BoxLaunchErrorCode::BoxSyncFailed,
        format!("The agent's configuration could not be synced into the box, so it was not started: {failure}"),
    )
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
    /// change set.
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
    /// True while another host still serves threads of this appdir (a host update): its MCP bridge entries are left alone. Otherwise every
    /// entry found at the start is a dead host's, and goes.
    pub other_host_serves: bool,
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
            other_host_serves: false,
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

/// A resolved agent CLI: its box path, and the PATH it was found under.
#[derive(Clone)]
struct BoxCli {
    bin: String,
    path: String,
}

/// The watch of one login file on this machine, and the launches whose box holds a copy of it.
struct LoginWatch {
    launches: Rc<RefCell<Vec<Rc<BoxLaunch>>>>,
    stop: Subscription,
}

fn version_key(connection: &Rc<dyn BoxConnection>, bin: &str) -> String {
    format!("{}\0{bin}", connection.box_id())
}

/// A box's git runner, on `connection` with the login PATH `path`.
struct BoxGit {
    connection: Rc<dyn BoxConnection>,
    path: String,
    runner: Rc<dyn GitRunner>,
}
impl BoxGit {
    fn new(connection: Rc<dyn BoxConnection>, path: String) -> Rc<Self> {
        let runner = create_box_git_runner(BoxGitRunnerInput { connection: connection.clone(), path: path.clone() });
        Rc::new(Self { connection, path, runner })
    }
}

/// The service behind [`create_agent_host_boxes`].
struct AgentHostBoxesImpl {
    appdir: String,
    tokens: Rc<dyn BoxTokenSource>,
    sync: Rc<dyn BoxSyncClient>,
    logger: Rc<dyn AdapterLogger>,
    tracker: BoxTokenTracker,
    now: Rc<dyn Fn() -> i64>,
    schedule: BoxSchedule,
    pool: BoxConnectionPool,
    /// The entries of hosts that died without closing their launches are gone; no launch starts before.
    stale_bridges_cleared: Promise<()>,
    install_commands: Option<IndexMap<AgentAdapterId, String>>,
    /// One install (or lookup) of a CLI per box at a time.
    cli_lookups: RefCell<IndexMap<String, Promise<Result<BoxCli>>>>,
    versions: RefCell<IndexMap<String, Promise<Option<String>>>>,
    git_runners: RefCell<IndexMap<String, Promise<Result<Rc<BoxGit>>>>>,
    /// The live launch of each thread whose CLI reads its login from a file in the box (Claude).
    credential_launches: RefCell<IndexMap<String, Rc<BoxLaunch>>>,
    login_files: Rc<dyn BoxLoginFiles>,
    /// By login file on this machine.
    login_watches: RefCell<IndexMap<String, LoginWatch>>,
    /// Per thread, the tail of its turn-start and turn-end daemon calls ([`Self::in_turn_order`]).
    turn_calls: RefCell<IndexMap<String, Promise<()>>>,
    proc_seq: Cell<i64>,
}
impl AgentHostBoxesImpl {
    /// The login file on this machine a launch's box login is a copy of, or `None` for an agent without one.
    fn host_login_path(launch: &BoxLaunch) -> Option<String> {
        let home = &launch.input.home.path;
        token_agent(launch.input.agent).filter(|_| !home.is_empty()).map(|agent| credential_path(home, agent))
    }

    /// Watch the launch's account login on this machine: every rewrite has the launch look whether the token changed
    /// ([`BoxLaunch::adopt_host_login`]). One watch per file, shared by its launches.
    fn watch_host_login(&self, launch: &Rc<BoxLaunch>) {
        let Some(path) = Self::host_login_path(launch) else { return };
        let watched = self.login_watches.borrow().get(&path).map(|entry| entry.launches.clone());
        let launches = watched.unwrap_or_else(|| {
            let launches: Rc<RefCell<Vec<Rc<BoxLaunch>>>> = Rc::default();
            let (watchers, logger) = (launches.clone(), self.logger.clone());
            let on_change = move || {
                let watchers = watchers.borrow().clone();
                for watcher in watchers {
                    let message = format!("box {}: could not hand {} the account's renewed login", watcher.box_.box_id, watcher.input.thread_id);
                    warn_on_failure(&logger, watcher.adopt_host_login(), message);
                }
            };
            let stop = self.login_files.watch(&path, Rc::new(on_change));
            self.login_watches.borrow_mut().insert(path, LoginWatch { launches: launches.clone(), stop });
            launches
        });
        let known = launches.borrow().iter().any(|watcher| Rc::ptr_eq(watcher, launch));
        if !known {
            launches.borrow_mut().push(launch.clone());
        }
    }

    fn unwatch_host_login(&self, launch: &Rc<BoxLaunch>) {
        let Some(path) = Self::host_login_path(launch) else { return };
        let Some(launches) = self.login_watches.borrow().get(&path).map(|entry| entry.launches.clone()) else { return };
        let watching = launches.borrow().len();
        launches.borrow_mut().retain(|watcher| !Rc::ptr_eq(watcher, launch));
        let left = launches.borrow().len();
        if left == watching || left > 0 {
            return;
        }
        let ended = self.login_watches.borrow_mut().shift_remove(&path);
        if let Some(entry) = ended {
            entry.stop.off();
        }
    }

    /// The access token of the launch's account login on this machine; `None` when the file has none (or is mid-rewrite).
    async fn host_login_token(&self, launch: &BoxLaunch) -> Result<Option<String>> {
        let text = self.host_login_text(launch).await?;
        let grant = token_agent(launch.input.agent).zip(text).and_then(|(agent, text)| grant_from_credentials(agent, &text));
        Ok(grant.map(|grant| grant.access_token))
    }

    /// The launch's account login file on this machine; `None` when there is none.
    async fn host_login_text(&self, launch: &BoxLaunch) -> Result<Option<String>> {
        match Self::host_login_path(launch) {
            Some(path) => self.login_files.read(&path).await,
            None => Ok(None),
        }
    }

    /// A detached process id: unique per launch, readable in the box's process list.
    fn new_proc_id(&self, input: &BoxLaunchInput) -> String {
        self.proc_seq.set(self.proc_seq.get() + 1);
        let base36 = |n: i64| num::to_string_radix(n as f64, 36);
        format!("{}{}-{}", Self::proc_id_prefix(input), base36((self.now)()), base36(self.proc_seq.get()))
    }

    /// The version `probe` finds, asked once per box and binary.
    fn cached_version(
        self: &Rc<Self>,
        connection: &Rc<dyn BoxConnection>,
        bin: &str,
        probe: impl Future<Output = Option<String>> + 'static,
    ) -> Promise<Option<String>> {
        let key = version_key(connection, bin);
        if let Some(known) = self.versions.borrow().get(&key) {
            return known.clone();
        }
        let entry = rt::spawn(probe);
        self.versions.borrow_mut().insert(key.clone(), entry.clone());
        // An unreadable version is asked again next time (the box may have been reinstalling).
        let (this, probed) = (self.clone(), entry.clone());
        rt::spawn(async move {
            if probed.await.is_none() {
                this.versions.borrow_mut().shift_remove(&key);
            }
        })
        .detach();
        entry
    }

    fn forget_version(&self, connection: &Rc<dyn BoxConnection>, bin: &str) {
        self.versions.borrow_mut().shift_remove(&version_key(connection, bin));
    }

    async fn launch(self: Rc<Self>, input: BoxLaunchInput) -> Result<Rc<BoxLaunch>> {
        let account_id = match input.home.kind {
            AccountHomeKind::Account => input.home.account_id.clone().unwrap_or_default(),
            _ => String::new(),
        };
        // The System account (the daemon user's own CLI logins) never runs in a box: its tokens are refreshed outside Orquester, so
        // the broker cannot hand one out safely.
        if token_agent(input.agent).is_some() && account_id.is_empty() {
            return Err(BoxLaunchError::new(
                BoxLaunchErrorCode::BoxSystemAccount,
                "Chats in a box project run with an Orquester-managed account. Pick an account for this chat (Settings → Accounts adds one), then send the message again.",
            )
            .into());
        }
        self.stale_bridges_cleared.clone().await;
        let error = match self.launch_once(&input, &account_id).await {
            Ok(launch) => return Ok(launch),
            Err(error) => error,
        };
        // The box's link dropped mid-launch: orq-agent restarted, as when the update it deferred while the chat's CLI ran applies the moment a
        // launch stops that CLI (an account switch). The pool waits for the link to come back; the launch runs again from the start, once.
        let dropped = error.downcast_ref::<BoxLaunchError>().is_some_and(|error| is_link_drop(error.cause.as_ref()));
        if !dropped || input.signal.as_ref().is_some_and(AbortSignal::aborted) {
            return Err(error);
        }
        let message = format!("box {}: the link dropped while {} launched; launching again once it is back", input.box_.box_id, input.thread_id);
        self.logger.warn(&message, None);
        self.launch_once(&input, &account_id).await
    }

    async fn launch_once(self: &Rc<Self>, input: &BoxLaunchInput, account_id: &str) -> Result<Rc<BoxLaunch>> {
        let wait = WaitBoxConnectedOptions { timeout_ms: None, signal: input.signal.clone() };
        let connection = self.pool.get(&input.box_, wait).await?;
        // The live connection's facts win: a re-provisioned agent may report a new path.
        let box_ = HostThreadBox { sys: (*connection.sys()).clone(), paths: connection.paths(), ..input.box_.clone() };

        // A leftover CLI of this thread is stopped BEFORE anything is synced: one still running would keep appending to the very transcript a
        // resume pushes (and the push compares against).
        if input.sync && input.agent != BoxLaunchAgent::Opencode {
            self.sweep_thread_procs(&connection, input).await?;
        }
        if input.sync {
            self.sync_launch(&box_.box_id, input).await.map_err(|error| sync_failed(&error).with_cause(error))?;
        }

        let cli = self.resolve_cli(&connection, input).await?;
        Ok(Rc::new(BoxLaunch {
            input: input.clone(),
            connection,
            box_,
            bin: cli.bin,
            box_path: cli.path,
            account_id: account_id.to_owned(),
            host: self.clone(),
            bridge_ids: RefCell::default(),
            closed: Cell::new(false),
            credential_writer: RefCell::default(),
            credential_work: RefCell::new(Promise::resolved(Ok(()))),
            credential_token: RefCell::default(),
            credential_written_at: Cell::new(0),
            adopt_queued: Cell::new(false),
            rejected_renewal: RefCell::default(),
            cancel_credential_timer: RefCell::default(),
        }))
    }

    /// Bring the CLI's config, and the transcript a resume needs, into the box.
    async fn sync_launch(&self, box_id: &str, input: &BoxLaunchInput) -> Result<()> {
        let config_root = input.config_root.as_ref().unwrap_or(&input.home.path);
        let prepared = input.profile.as_ref().map(|profile| &profile.prepared_dir);
        let roots = [config_root].into_iter().chain(&input.extra_config_roots).chain(prepared);
        let config_roots: IndexSet<String> = roots.filter(|root| !root.is_empty()).cloned().collect();
        if let Some(on_progress) = &input.on_progress {
            on_progress("Syncing the agent configuration into the box…");
        }
        let scope = BoxSyncScope { agent: input.agent, config_roots: config_roots.into_iter().collect(), thread_id: Some(input.thread_id.clone()) };
        self.sync.ensure_synced(box_id, &scope, input.signal.as_ref()).await?;
        // Also for a new session: this is what makes the box's history dir the shared one.
        let transcript = BoxTranscriptRequest {
            agent: input.agent,
            config_root: config_root.clone(),
            cwd: input.cwd.clone(),
            session_ref: input.resume_session_ref.clone(),
        };
        self.sync.push_for_resume(box_id, &transcript, input.signal.as_ref()).await
    }

    /// A thread starts its CLI only once its previous session is gone (one live session per thread), so a detached process of the thread still
    /// running in the box is a leftover: a host that died without its teardown never stopped it, and nothing would ever reattach to it. It is
    /// stopped here, before the new one starts and before its transcript is synced (never OpenCode's, whose server a project's threads share).
    /// A box that cannot list its processes, or a leftover that does not end, fails the start: the new CLI would run beside the old one.
    async fn sweep_thread_procs(&self, connection: &Rc<dyn BoxConnection>, input: &BoxLaunchInput) -> Result<()> {
        let prefix = Self::proc_id_prefix(input);
        let procs = connection.request(box_methods::ProcList, BoxNoParams {}, Default::default()).await.map_err(|error| {
            let failure = describe_box_failure(&error);
            BoxLaunchError::new(
                BoxLaunchErrorCode::BoxUnavailable,
                format!("The box could not list its processes, so this chat could not make sure an earlier run of its agent has stopped: {failure}"),
            )
            .with_cause(error)
        })?;
        let box_id = connection.box_id();
        for proc in procs.iter().filter(|proc| proc.proc_id.starts_with(&prefix)) {
            if proc.running {
                let (agent, thread_id) = (input.agent.as_str(), &input.thread_id);
                self.logger.warn(&format!("box {box_id}: stopping a {agent} process an earlier host left running for {thread_id}"), None);
                self.stop_leftover(connection, proc).await?;
            }
            // The box refuses to release a process that still runs (BUSY): only an ended one is released.
            let params = BoxProcReleaseParams { proc_id: proc.proc_id.clone() };
            if let Err(error) = connection.request(box_methods::ProcRelease, params, Default::default()).await {
                self.logger.warn(&format!("box {box_id}: could not release the ended process {}", proc.proc_id), Some((&error).into()));
            }
        }
        Ok(())
    }

    /// SIGKILL a leftover and wait for the box to report its exit (on an attach from its current output end, the one exit signal the protocol
    /// has) within [`LEFTOVER_STOP_DEADLINE_MS`]. An attach that ends without the exit (the link dropped) is settled by listing again.
    async fn stop_leftover(&self, connection: &Rc<dyn BoxConnection>, proc: &BoxDetachedProcInfo) -> Result<()> {
        let handle = connection.attach(&proc.proc_id, proc.output_bytes)?;
        // Nobody reads the leftover's output: drained, so it never holds the exit back.
        handle.stdout().resume();
        handle.stderr().resume();
        let exited: Deferred<bool> = Deferred::new();
        let done = |value: bool| {
            let exited = exited.clone();
            move || {
                exited.resolve(value);
            }
        };
        let timer = set_timeout(LEFTOVER_STOP_DEADLINE_MS, done(false)).unref();
        let (gone, detached, failed) = (done(true), done(false), done(false));
        handle.once_exit(move |_, _| gone());
        handle.on_detached(detached);
        handle.once_error(move |_| failed());
        let params = BoxProcSignalParams { proc_id: proc.proc_id.clone(), signal: SIGKILL.to_string() };
        if connection.request(box_methods::ProcSignal, params, Default::default()).await.is_err() {
            handle.kill(Some(SIGKILL));
        }
        let ended = exited.promise().await;
        timer.clear();
        if ended {
            return Ok(());
        }
        let listed = connection.request(box_methods::ProcList, BoxNoParams {}, Default::default()).await;
        if listed.is_ok_and(|listed| listed.iter().find(|entry| entry.proc_id == proc.proc_id).is_none_or(|entry| !entry.running)) {
            return Ok(());
        }
        Err(BoxLaunchError::new(
            BoxLaunchErrorCode::BoxUnavailable,
            "An earlier run of this chat's agent is still running in the box and could not be stopped. Try again in a moment, or restart the box.",
        )
        .into())
    }

    /// Every detached process id of a thread's agent starts with this.
    fn proc_id_prefix(input: &BoxLaunchInput) -> String {
        let thread = rt::re!(r"[^A-Za-z0-9-]", "g").replace(&input.thread_id, "");
        format!("agent-{}-{}-", input.agent.as_str(), str16::slice(&thread, 0, 36))
    }

    fn resolve_cli(self: &Rc<Self>, connection: &Rc<dyn BoxConnection>, input: &BoxLaunchInput) -> Promise<Result<BoxCli>> {
        let key = format!("{}\0{}", connection.box_id(), input.agent.as_str());
        // One that has ended waits only for its removal below.
        if let Some(lookup) = self.cli_lookups.borrow().get(&key).filter(|lookup| !lookup.is_settled()) {
            return lookup.clone();
        }
        let adapter = adapter_of(input.agent);
        let on_progress = input.on_progress.clone();
        let system_packages = input.box_.system_packages == Some(true);
        let (this, connection) = (self.clone(), connection.clone());
        let entry = rt::spawn(async move {
            let path = box_login_path(&connection, false).await?;
            let install_command = this.install_commands.as_ref().and_then(|commands| commands.get(&adapter)).cloned();
            let options = EnsureBoxAgentCliInput { path, on_progress, system_packages, install_command };
            let BoxAgentCli { bin, path, installed } = ensure_box_agent_cli(&connection, adapter, options).await?;
            if installed {
                this.versions.borrow_mut().clear();
            }
            Ok(BoxCli { bin, path })
        });
        self.cli_lookups.borrow_mut().insert(key.clone(), entry.clone());
        // A failed lookup (an install that did not work) is tried again on the next start; a found CLI is re-checked then too, so an uninstall
        // in the box is noticed.
        let (this, looked_up) = (self.clone(), entry.clone());
        rt::spawn(async move {
            let _ = looked_up.clone().await;
            this.cli_lookups.borrow_mut().retain(|known, lookup| *known != key || !lookup.ptr_eq(&looked_up));
        })
        .detach();
        entry
    }

    /// Replace a box's git runner once its login PATH is another: a runner made while the PATH probe failed has only the fallback one. The probe
    /// may take its whole deadline again, so no git command waits for it.
    fn renew_git_runner(self: &Rc<Self>, box_id: &str, entry: &Promise<Result<Rc<BoxGit>>>) {
        let (this, box_id, entry) = (self.clone(), box_id.to_owned(), entry.clone());
        rt::spawn(async move {
            let Ok(held) = entry.clone().await else { return };
            let Ok(path) = box_login_path(&held.connection, false).await else { return };
            if path != held.path && this.git_runners.borrow().get(&box_id).is_some_and(|current| current.ptr_eq(&entry)) {
                let renewed = Promise::resolved(Ok(BoxGit::new(held.connection.clone(), path)));
                this.git_runners.borrow_mut().insert(box_id, renewed);
            }
        })
        .detach();
    }

    /// Run a thread's turn-start or turn-end daemon calls one after another, in the order the turns started and ended: a start mark sent while
    /// the previous turn's end is still in flight would otherwise be cleared by it, and a short turn's end could overtake its own start. Never
    /// blocks the turn (callers do not wait); every call has its own deadline, so the chain always moves on. `run` logs its own failures.
    fn in_turn_order(self: &Rc<Self>, thread_id: &str, run: impl Future<Output = ()> + 'static) {
        let earlier = self.turn_calls.borrow().get(thread_id).cloned();
        let next = rt::spawn(async move {
            rt::promise::tick().await;
            if let Some(earlier) = earlier {
                earlier.await;
            }
            run.await;
        });
        self.turn_calls.borrow_mut().insert(thread_id.to_owned(), next.clone());
        let (this, thread_id) = (self.clone(), thread_id.to_owned());
        rt::spawn(async move {
            next.clone().await;
            this.turn_calls.borrow_mut().retain(|id, tail| *id != thread_id || !tail.ptr_eq(&next));
        })
        .detach();
    }

    /// The "Run in box" switches for `agent`: Agent config's (`box-mcp.json`) plus the profile's own items.
    async fn run_in_box_names(&self, agent: BoxLaunchAgent, profile: Option<&HostThreadProfile>) -> IndexSet<String> {
        // No switches set: every server runs on the host.
        let settings = read_json(&box_mcp_settings_path(&self.appdir)).await;
        let mut names = settings.map(|settings| run_in_box_server_names(&settings, agent.as_str())).unwrap_or_default();
        // An unreadable profile source runs its servers on the host: the safe default.
        if let Some(profile) = profile
            && let Ok(dir) = session_profile_dir(&self.appdir, &profile.profile_id)
            && let Ok(manifest) = read_json(&path::join(&[&dir, "profile.json"])).await
        {
            for item in json::get_array(&manifest, &["items"]).into_iter().flatten() {
                let in_box = json::get_str(item, &["kind"]) == Some("mcp")
                    && json::get_bool(item, &["enabled"]) != Some(false)
                    && json::get_bool(item, &["mcp", "runInBox"]) == Some(true);
                if let Some(name) = json::get_str(item, &["name"]).filter(|_| in_box) {
                    names.insert(name.to_owned());
                }
            }
        }
        names
    }
}

async fn read_json(path: &str) -> Result<Value> {
    json::parse(&fs::read_file_to_string(path).await?)
}

/// On the `Rc`: what a call starts holds the service until it is done.
impl AgentHostBoxes for Rc<AgentHostBoxesImpl> {
    fn launch(&self, input: BoxLaunchInput) -> Promise<Result<Rc<BoxLaunch>>> {
        rt::spawn(AgentHostBoxesImpl::launch(self.clone(), input))
    }

    fn turn_ended(&self, input: BoxTurnEnd) {
        let Some(agent) = BoxSyncAgent::from_name(input.adapter.as_str()) else { return };
        let (box_id, thread_id) = (input.box_.box_id.clone(), input.thread_id.clone());
        // A login file that runs short is renewed while the CLI is between turns.
        let launch = self.credential_launches.borrow().get(&thread_id).cloned();
        if let Some(launch) = launch {
            let message = format!("box {box_id}: the login of {thread_id} could not be renewed after its turn");
            warn_on_failure(&self.logger, launch.refresh_credentials(), message);
        }
        let config_root = box_config_root_of(BoxConfigRootInput {
            adapter: input.adapter,
            home_path: input.home_path.as_deref(),
            launch_env: input.launch_env.as_ref(),
            profile: input.profile.as_ref(),
        });
        let session_ref = box_session_ref_of(input.adapter, &input.resume_cursor);
        let transcript = config_root.map(|config_root| BoxTranscriptRequest { agent, config_root, cwd: input.cwd, session_ref });
        let this = self.clone();
        self.in_turn_order(&input.thread_id, async move {
            if let Some(transcript) = transcript
                && let Err(error) = this.sync.pull_after_turn(&box_id, &transcript, None).await
            {
                let message = format!("box {box_id}: the transcript of {thread_id} could not be mirrored back after its turn");
                this.logger.warn(&message, Some((&error).into()));
            }
            if let Err(error) = this.sync.turn_ended(&box_id, &thread_id, None).await {
                let message = format!("box {box_id}: the turn's configuration changes of {thread_id} could not be collected");
                this.logger.warn(&message, Some((&error).into()));
            }
        });
    }

    fn turn_started(&self, input: BoxTurnStart) {
        let (this, box_id, thread_id) = (self.clone(), input.box_.box_id, input.thread_id.clone());
        self.in_turn_order(&input.thread_id, async move {
            if let Err(error) = this.sync.turn_started(&box_id, &thread_id, None).await {
                // Not fatal: the turn's box changes are then grouped by the daemon's idle debounce.
                let message = format!("box {box_id}: the start of a turn of {thread_id} could not be noted for its configuration changes");
                this.logger.warn(&message, Some((&error).into()));
            }
        });
    }

    fn git_runner(&self, box_: &HostThreadBox) -> Promise<Result<Rc<dyn GitRunner>>> {
        let held = self.git_runners.borrow().get(&box_.box_id).cloned();
        if let Some(entry) = held {
            self.renew_git_runner(&box_.box_id, &entry);
            return rt::spawn(async move { Ok(entry.await?.runner.clone()) });
        }
        let (this, wanted) = (self.clone(), box_.clone());
        let entry = rt::spawn(async move {
            let connection = this.pool.get(&wanted, WaitBoxConnectedOptions::default()).await?;
            let path = box_login_path(&connection, false).await?;
            Ok(BoxGit::new(connection, path))
        });
        self.git_runners.borrow_mut().insert(box_.box_id.clone(), entry.clone());
        let (this, box_id, opening) = (self.clone(), box_.box_id.clone(), entry.clone());
        rt::spawn(async move {
            if opening.clone().await.is_err() {
                this.git_runners.borrow_mut().retain(|id, entry| *id != box_id || !entry.ptr_eq(&opening));
            }
        })
        .detach();
        rt::spawn(async move { Ok(entry.await?.runner.clone()) })
    }
}

/// The one box service of a host process.
pub fn create_agent_host_boxes(options: AgentHostBoxesOptions) -> Rc<dyn AgentHostBoxes> {
    let now = options.now.unwrap_or_else(|| Rc::new(rt::time::now_ms));
    let schedule = options.schedule.unwrap_or_else(|| {
        Rc::new(|callback, delay_ms| {
            let timer = set_timeout(delay_ms, callback).unref();
            Rc::new(move || timer.clear())
        })
    });
    let login_files = options.login_files.unwrap_or_else(|| Rc::new(node_credential_files(&agent_accounts_dir(&options.appdir))));
    let stale_bridges_cleared = if options.other_host_serves {
        Promise::resolved(())
    } else {
        let (appdir, logger) = (options.appdir.clone(), options.logger.clone());
        rt::spawn(async move {
            if let Err(error) = clear_mcp_bridge_entries(&appdir).await {
                logger.warn("boxes: could not remove the MCP bridge entries an earlier host left", Some((&error).into()));
            }
        })
    };
    Rc::new(Rc::new(AgentHostBoxesImpl {
        appdir: options.appdir,
        tokens: options.tokens,
        sync: options.sync,
        logger: options.logger,
        tracker: BoxTokenTracker::new(now.clone()),
        now,
        schedule,
        pool: BoxConnectionPool::new(options.connector),
        stale_bridges_cleared,
        install_commands: options.install_commands,
        cli_lookups: RefCell::default(),
        versions: RefCell::default(),
        git_runners: RefCell::default(),
        credential_launches: RefCell::default(),
        login_files,
        login_watches: RefCell::default(),
        turn_calls: RefCell::default(),
        proc_seq: Cell::new(0),
    }))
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

#[cfg(test)]
#[path = "launch_info_test.rs"]
mod launch_info_test;
