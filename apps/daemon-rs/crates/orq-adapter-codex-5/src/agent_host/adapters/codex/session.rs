//! Port of apps/daemon/src/agent-host/adapters/codex/session.ts
//!
//! Codex adapter: one `codex app-server` child per thread.
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/CodexSessionRuntime.ts`, reimplemented without Effect and with the deadlines T3
//! lacks (T3's `initialize` is an unbounded await, which turns a provider that starts but never answers into a permanently `starting`
//! thread).
//!
//! The invariants this module exists to hold:
//!
//! - **A running state never outlives its process.** The exit settles the in-flight turn, closes every live task `stopped`, fails every parked
//!   request and only then emits `session.exited`.
//! - **Settle before interrupt.** Every pending approval and user-input request is cancelled and emitted as resolved BEFORE `turn/interrupt`
//!   reaches the provider. On this CLI the interrupt itself needs no settling, but it abandons open requests and `inProgress` items: no
//!   `item/completed` ever comes for them, and no `serverRequest/resolved` before the turn's end (fixtures README observation 5; whether the one
//!   that follows the end is the server's own resolution is read, not captured: observation 20). Settling first answers each request while the
//!   server still holds it, in either reading.
//! - **Interrupt is turn-scoped**, enforced client-side: a stale turn id is a hard `-32600 "no active turn to interrupt"` on the wire, not a
//!   no-op.
//! - **A card nobody answered ends with the wait on it.** The end of the turn that raised it (this thread's own or a collab child's), its
//!   thread's close, or a `serverRequest/resolved` naming it settles it as a Stop would, once, on the stamps it was opened with, and answers
//!   nothing on the wire, which is safe whether or not the server still holds the request (`requests.rs`; fixtures README observation 20).
//! - **Plan mode is sticky**, so `collaborationMode` is sent on every turn including `{mode:"default"}` (fixtures README observation 9).
//! - **Every interrupt through the adapter pauses an active goal first**: `turn/interrupt` alone leaves the goal active and Codex
//!   starts its next continuation turn at once. That is the user's Stop AND the host's turn watchdog, whose stall interrupt goes through the same
//!   [`CodexSession::interrupt_turn`]: one owner for a goal's turns, so a goal whose turn stalls is interrupted and paused, never interrupted and
//!   continued. A session stop (a deploy's drain-restart) never pauses: Codex continues the goal on resume.
//! - **An active goal's turns belong to the host's watchdog**: this session's own liveness watchdog stands down while the tracked goal is active,
//!   and takes the turn back when it no longer is.
//!
//! The class is one struct with its methods split by concern: `lifecycle` (start, stop, the exit, stderr, the emit plumbing), `open` (the
//! thread's open or resume: MCP names, the box's login and servers, a profile's skills), `turns` (send, interrupt, background work), `history`
//! (compact, read, rewind), `goals`, `inbound` (notifications, MCP App and image capture), `requests` (server requests and their cards),
//! `liveness` (the watchdog), `mcp_apps` (an app's own requests). Its state is in `state` and in the fields below.
//!
//! **Shared state.** The session is an `Rc<CodexSession>`; each piece of its state is its own `Cell` or `RefCell`, copied out before any callback,
//! event or `.await`: `emit`, a settled card and the normaliser's thread id all re-enter it. A call that answers a [`Promise`] has done everything
//! up to its first wait when it returns, and runs to its end whether or not the promise is awaited.
mod goals;
mod history;
mod inbound;
mod lifecycle;
mod liveness;
mod mcp_apps;
mod open;
mod requests;
mod state;
mod turns;

pub use turns::{CodexInterruptOptions, CodexSendTurnInput};

use self::state::{LiveTask, ParkedRequest, RequestBookkeeping};
use super::profile::CodexProfileLaunch;
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_adapter_codex_3::agent_host::adapters::codex::generated::protocol::v2::ThreadHistoryMode;
use orq_adapter_codex_3::agent_host::adapters::codex::goal::{CodexGoalTracker, CodexGoalTrackerOptions};
use orq_adapter_codex_3::agent_host::adapters::codex::protocol::CodexPeer;
use orq_adapter_codex_3::agent_host::adapters::codex::usage::CodexUsageTracker;
use orq_adapter_codex_4::agent_host::adapters::codex::image_generation::CodexImageOutcome;
use orq_adapter_codex_4::agent_host::adapters::codex::normalise::{CodexNormaliser, CodexNormaliserOptions, RuntimeEventDraft};
use orq_adapter_codex_4::agent_host::adapters::codex::session_tools::{CodexConfigValue, CodexSessionToolsLaunch, CodexThreadConfig};
use orq_adapter_opencode_1::agent_host::adapters::codex::probe::CODEX_SLASH_COMMANDS;
use orq_adapters_1::agent_host::adapters::mcp_app_capture::{
    MCP_APP_READ_CACHE_MS, MCP_APP_TOOLS_CACHE_MS, McpAppFrameHold, McpAppSessionCache, McpAppSnapshotStore,
};
use orq_agent_host_boxes_1::agent_host::adapter::{AdapterContext, AdapterMcpTool, SessionCatalog};
use orq_agent_host_boxes_1::agent_host::boxes::{BoxLaunch, BoxMcpBridgeOwner, BoxSpawnInput};
use orq_agent_host_orchestration_1::agent_host::boxes::mcp_plan::{McpBridgePlan, McpServerSpec};
use orq_agent_host_session_tools_1::agent_host::support::spawn::ProviderChild;
use orq_agent_host_support_1::agent_host::support::stderr::{ClassifyOptions, StderrCapture};
use orq_agent_host_support_2::agent_host::support::provider_leftovers::ProviderLeftovers;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentGoal, ApprovalDecision, McpAppReference, ModelSelection, ProviderSession, ProviderSessionStatus, RuntimeMode, Skill,
};
use orq_boxes_1::boxes::contracts::AgentTokenGrant;
use rt::time::Timer;
use rt::{Deferred, Env, Promise, Result};
use serde::Serialize;
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// The context the user gave the chat's model (`context_windows.rs`), as thread config keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct CodexAutoCompact {
    pub model_context_window: i64,
    pub model_auto_compact_token_limit: i64,
}

/// [`CodexSessionOptions::session_tools`].
#[derive(Clone)]
pub struct CodexSessionToolsGrant {
    pub launch: CodexSessionToolsLaunch,
    /// Called once the child is gone.
    pub revoke: Rc<dyn Fn()>,
}

/// What a [`CodexSession`] runs on.
#[derive(Clone)]
pub struct CodexSessionOptions {
    pub context: AdapterContext,
    pub thread_id: String,
    pub cwd: String,
    /// Absolute, already expanded: nothing shell-expands an env value.
    pub codex_home: Option<String>,
    pub bin: String,
    pub env: Env,
    pub runtime_mode: RuntimeMode,
    pub model_selection: ModelSelection,
    /// The context the user gave the chat's model.
    pub auto_compact: Option<CodexAutoCompact>,
    /// A cursor that fails its shape check means "no resume", **never** an error. `Some(Value::Null)` is an explicit null.
    pub resume_cursor: Option<Value>,
    /// Fail the start rather than fall back to a fresh thread.
    pub require_resume: bool,
    /// The fold's goal for this thread, so only a real change becomes a `thread.goal.updated`: a resume that finds the goal the
    /// thread already shows is no news.
    pub known_goal: Option<AgentGoal>,
    /// This start restarts the session for an account switch. A goal lives in `goals_1.sqlite` under the thread's `CODEX_HOME`,
    /// which managed homes do not share, so the new home may not know it: it is re-created rather than reported cleared.
    pub carry_goal: bool,
    pub emit: Rc<dyn Fn(RuntimeEventDraft)>,
    /// The session has settled for good, so the adapter can forget it. Handed the session, for the adapter to tell it from a later one of the
    /// thread (TS compares the closure's own `session`).
    pub on_closed: Rc<dyn Fn(&Rc<CodexSession>)>,
    /// The thread's `orquester` session-tool server, present only when a toolkit is registered. Its credential is
    /// already in `env`.
    pub session_tools: Option<CodexSessionToolsGrant>,
    /// MCP servers to switch off when the thread has NO session-tool grant (its denials never fail open); with a grant they
    /// ride `session_tools.launch.deny`.
    pub denied_mcp_servers: Vec<String>,
    /// What the thread's MCP Apps told the agent (`ui/update-model-context`), keyed by app, read at every `turn/start`:
    /// each rides as UNTRUSTED `additionalContext`, text an MCP server wrote, which Codex renders as quoted user-side input, never as
    /// instructions. Codex resends an entry only when it changed.
    pub app_context: Option<Rc<dyn Fn() -> IndexMap<String, String>>>,
    /// The adapter's stored MCP App snapshots, so an unchanged document is stored once per thread.
    pub mcp_app_snapshots: Option<Rc<McpAppSnapshotStore>>,
    /// An Agent Profile thread (`profile.rs`): `codex_home` is its prepared home. The child MUST report that home on
    /// `initialize` (else the start fails, never a Global launch), and every `thread/start`/`thread/resume` switches off the skills that are not
    /// the profile's, from a fresh `skills/list`.
    pub profile: Option<CodexProfileLaunch>,
    /// boxes: `codex app-server` runs in this box. `cwd`, `codex_home` and `bin` above are then the BOX's;
    /// `env` is the box env. The session logs in with `chatgptAuthTokens` (a brokered access token, never a refresh token), answers
    /// `account/chatgptAuthTokens/refresh` through the broker, and moves the thread's own MCP servers to the host behind `orq-agent mcp-bridge`.
    pub box_: Option<CodexBoxLaunch>,
}

/// What a session uses of a [`BoxLaunch`]: the seam a test gives a scripted child through.
#[async_trait(?Send)]
pub trait CodexBoxHost {
    /// The provider child, in the box.
    fn spawn(&self, input: BoxSpawnInput) -> Rc<ProviderChild>;
    /// A fresh access token for the launch's account. `rejected_access_token`: the token the app-server was refused with.
    async fn token(&self, rejected_access_token: Option<&str>) -> Result<AgentTokenGrant>;
    /// Plan the launch's MCP servers and register every bridged one, until the launch closes.
    async fn bridge_mcp_servers(&self, servers: &[McpServerSpec]) -> Result<McpBridgePlan>;
}
#[async_trait(?Send)]
impl CodexBoxHost for BoxLaunch {
    fn spawn(&self, input: BoxSpawnInput) -> Rc<ProviderChild> {
        BoxLaunch::spawn(self, input).into()
    }
    async fn token(&self, rejected_access_token: Option<&str>) -> Result<AgentTokenGrant> {
        BoxLaunch::token(self, None, None, rejected_access_token).await
    }
    async fn bridge_mcp_servers(&self, servers: &[McpServerSpec]) -> Result<McpBridgePlan> {
        Ok(BoxLaunch::bridge_mcp_servers(self, servers, BoxMcpBridgeOwner::Launch).await?.plan)
    }
}

/// A box start's pieces (`mod.rs` builds them).
#[derive(Clone)]
pub struct CodexBoxLaunch {
    /// An `Rc<BoxLaunch>` in the daemon.
    pub launch: Rc<dyn CodexBoxHost>,
    /// Removed from `orq-agent`'s own environment.
    pub env_unset: Vec<String>,
    /// The host's environment for this launch: what a server that runs on the host reads its variables from.
    pub host_env: Env,
    /// HOST path of the CODEX_HOME the box's is a synced copy of (the account home, or a profile's prepared home): its `config.toml` holds the
    /// MCP server definitions with their secrets, which the box's copy has blanked.
    pub host_codex_home: Option<String>,
}

/// One live `codex app-server` child.
pub struct CodexSession {
    pub thread_id: String,
    me: Weak<CodexSession>,
    options: CodexSessionOptions,
    usage: Rc<CodexUsageTracker>,
    /// The thread's goal as this session knows it: seeded from the fold, fed by the normaliser's goal arms and by the replies to this
    /// session's own goal requests, and read by Stop.
    goals: Rc<CodexGoalTracker>,
    /// `/goal` commands waiting for [`CodexGoalTracker::settled`]; one whose wait ran out is settled, and dropped at the next release.
    goal_settle_waiters: RefCell<Vec<Deferred<()>>>,
    normaliser: Rc<CodexNormaliser>,
    /// The name our server has in this thread once `start` read the config; "" without a grant.
    session_tools_server_name: RefCell<Option<String>>,
    /// The MCP servers this thread's effective config defines (`config/read`); `None` when unread.
    effective_mcp_servers: RefCell<Option<IndexSet<String>>>,
    /// boxes: the overrides that bridge this box thread's own MCP servers to the host.
    box_mcp_overrides: RefCell<Option<IndexMap<String, CodexConfigValue>>>,
    /// A profile thread's skill switch-offs (`profile.rs`), read by `start` before the thread opens.
    profile_skills_config: RefCell<CodexThreadConfig>,
    /// A profile thread's skills as its last start listed them, minus the switched-off ones.
    profile_skills: RefCell<Option<Vec<Skill>>>,
    /// The excerpt must be redacted before it leaves the host: home paths collapsed to `~` as well as token masking. The redaction
    /// only collapses the dirs it is handed, so the account home and the daemon HOME are both passed, or every Codex warning leaks
    /// `/var/lib/orquester/daemon/agent-accounts/codex/<accountId>/home/...` (which also discloses the account id) into `events.ndjson`.
    /// The account home and the daemon HOME, collapsed to `~` in what leaves the host.
    home_dirs: Vec<String>,
    stderr: StderrCapture,
    pending_approvals: RefCell<IndexMap<String, ParkedRequest<ApprovalDecision>>>,
    pending_user_inputs: RefCell<IndexMap<String, ParkedRequest<Map<String, Value>>>>,
    /// By task id.
    live_tasks: RefCell<IndexMap<String, LiveTask>>,
    /// Item ids the user was actually asked about. An item that completes `declined` WITHOUT one of these was refused by the CLI's own policy,
    /// not by the user, and that is recorded as `tool.denied`. This thread's own items; a collab child's are in `child_requests`.
    asked_item_ids: RefCell<IndexSet<String>>,
    /// `fileChange` item id → the `FileUpdateChange`s it declared.
    ///
    /// `item/fileChange/requestApproval` is a MUCH thinner shape than the command one: it carries no `availableDecisions`, no path and **no diff
    /// at all**. The diff lives on the `item/started` `fileChange` item that precedes it, so "an approval card must be rendered by joining on
    /// `itemId`, not from the request alone" (fixtures README obs. 2). The card cannot do that join (it never sees the item payload), so the
    /// adapter does it here. This thread's own items; a collab child's are in `child_requests`.
    file_changes_by_item: RefCell<IndexMap<String, Vec<Value>>>,
    /// The same two bookkeeping sets for each collab child, by child thread id, under the child's namespaced item ids (`child_item_id`, as its
    /// rows carry them). Kept apart because a child works on past the parent's turn: its card can stay open while the parent's `wait` returns
    /// and the parent's turn settles, and clearing its entries there read the user's decline as "you were not asked" and lost its diff. They end
    /// with the child's own `turn/completed` or `thread/closed` (as its still-open cards do), a Stop, or the exit.
    child_requests: RefCell<IndexMap<String, RequestBookkeeping>>,

    child: RefCell<Option<Rc<ProviderChild>>>,
    /// This launch's leftover sweep (local launches only).
    leftovers: RefCell<Option<Rc<ProviderLeftovers>>>,
    peer: RefCell<Option<Rc<CodexPeer>>>,
    provider_thread_id: RefCell<Option<String>>,
    history_mode: RefCell<ThreadHistoryMode>,
    announced_thread_id: RefCell<Option<String>>,
    status: Cell<ProviderSessionStatus>,
    last_error: RefCell<Option<String>>,
    active_turn_id: RefCell<Option<String>>,
    /// The compaction asked for whose turn has not started; `true` once a Stop found no turn of it to interrupt.
    pending_compaction: RefCell<Option<Rc<Cell<bool>>>>,
    model_selection: RefCell<ModelSelection>,
    host_initiated_close: Cell<bool>,
    exit_handled: Cell<bool>,
    closed_promise: RefCell<Option<Promise<()>>>,
    request_seq: Cell<i64>,
    /// boxes: the access token the box's app-server holds: the login's, then each refresh answer's. A refresh request means the provider refused
    /// it, so it goes to the broker as the rejected one (renewed rather than handed out again).
    box_access_token: RefCell<Option<String>>,
    /// Unique per PROVIDER SESSION.
    ///
    /// A request id must be unique for the lifetime of the THREAD, not of the connection: a thread outlives its provider sessions (a host
    /// restart, then `thread/resume`), while the counter restarts at 1 with every new session. Without this epoch the first approval of session
    /// two is spelled exactly like the first approval of session one, which the host has already resolved and tombstoned, so the new card was
    /// swallowed and the turn hung on a prompt the user never saw.
    request_epoch: String,
    liveness_timer: RefCell<Option<Timer>>,
    /// `Date.now()` of the last activity.
    last_activity_at: Cell<i64>,
    /// True once any MCP server has reported startup on this connection: the cheap live signal that MCP is configured at all, which gates the
    /// before-turn `config/mcpServer/reload`.
    saw_mcp_server: Cell<bool>,
    /// MCP Apps: while an app's resource is read for a completed call, every later frame waits here, so the call's row, with
    /// its app, keeps its place ahead of the reply and the turn's end.
    frames: Rc<McpAppFrameHold>,
    /// An app's snapshot by server + URI, reused for a while without pausing the stream again.
    app_reads: McpAppSessionCache<McpAppReference>,
    /// A server's tools for an app's requests; dropped when an MCP server restarts.
    app_tools: McpAppSessionCache<Vec<AdapterMcpTool>>,
    /// Codex's own images this session already stored, by provider thread + item: a completion seen again reuses the
    /// outcome rather than storing the picture twice.
    stored_images: RefCell<IndexMap<String, CodexImageOutcome>>,
    created_at: String,
    updated_at: RefCell<String>,
}

impl CodexSession {
    /// `new CodexSession(options)`: nothing is started. Draws one `uuid`, then one `now_iso`.
    pub fn new(options: CodexSessionOptions) -> Rc<Self> {
        // Through the `IdGen` seam, so a captured event log stays byte-stable.
        let request_epoch = options.context.ids.uuid();
        let created_at = options.context.clock.now_iso();
        Rc::new_cyclic(|me: &Weak<Self>| {
            let frames = {
                let logger = options.context.logger.clone();
                let thread_id = options.thread_id.clone();
                McpAppFrameHold::new(move |error| {
                    logger.error("codex: a held frame failed", Some(json!({ "threadId": thread_id, "error": error.message() }).into()));
                })
            };
            let usage = Rc::new(CodexUsageTracker::new());
            let goals = Rc::new(CodexGoalTracker::new(CodexGoalTrackerOptions {
                known: options.known_goal.clone(),
                carry: options.carry_goal,
                // The progress throttle runs on the host's clock seam, like every stamp.
                now: {
                    let clock = options.context.clock.clone();
                    Some(Rc::new(move || clock.now().get_time() as i64))
                },
            }));
            let normaliser = Rc::new(CodexNormaliser::new(CodexNormaliserOptions {
                usage: usage.clone(),
                own_thread_id: {
                    let me = me.clone();
                    Some(Rc::new(move || me.upgrade().and_then(|session| session.provider_thread_id.borrow().clone())))
                },
                goals: Some(goals.clone()),
            }));
            let home_dirs: Vec<String> =
                [options.codex_home.as_ref(), options.env.get("HOME")].into_iter().flatten().filter(|dir| !dir.is_empty()).cloned().collect();
            let stderr = StderrCapture::new(ClassifyOptions { home_dirs: home_dirs.clone(), ..Default::default() });
            Self {
                thread_id: options.thread_id.clone(),
                me: me.clone(),
                usage,
                goals,
                goal_settle_waiters: RefCell::default(),
                normaliser,
                session_tools_server_name: RefCell::default(),
                effective_mcp_servers: RefCell::default(),
                box_mcp_overrides: RefCell::default(),
                profile_skills_config: RefCell::default(),
                profile_skills: RefCell::default(),
                home_dirs,
                stderr,
                pending_approvals: RefCell::default(),
                pending_user_inputs: RefCell::default(),
                live_tasks: RefCell::default(),
                asked_item_ids: RefCell::default(),
                file_changes_by_item: RefCell::default(),
                child_requests: RefCell::default(),
                child: RefCell::default(),
                leftovers: RefCell::default(),
                peer: RefCell::default(),
                provider_thread_id: RefCell::default(),
                history_mode: RefCell::new(ThreadHistoryMode::Paginated),
                announced_thread_id: RefCell::default(),
                status: Cell::new(ProviderSessionStatus::Starting),
                last_error: RefCell::default(),
                active_turn_id: RefCell::default(),
                pending_compaction: RefCell::default(),
                model_selection: RefCell::new(options.model_selection.clone()),
                host_initiated_close: Cell::default(),
                exit_handled: Cell::default(),
                closed_promise: RefCell::default(),
                request_seq: Cell::default(),
                box_access_token: RefCell::default(),
                request_epoch,
                liveness_timer: RefCell::default(),
                last_activity_at: Cell::new(rt::time::now_ms()),
                saw_mcp_server: Cell::default(),
                frames,
                app_reads: McpAppSessionCache::new(MCP_APP_READ_CACHE_MS),
                app_tools: McpAppSessionCache::new(MCP_APP_TOOLS_CACHE_MS),
                stored_images: RefCell::default(),
                updated_at: RefCell::new(created_at.clone()),
                created_at,
                options,
            }
        })
    }

    /// The session as the host lists it. `resume_cursor` is `{threadId}`, once the provider's thread is known.
    pub fn summary(&self) -> ProviderSession {
        ProviderSession {
            thread_id: self.thread_id.clone(),
            status: self.status.get(),
            runtime_mode: self.options.runtime_mode,
            cwd: Some(self.options.cwd.clone()),
            model: Some(self.model_selection.borrow().model.clone()),
            resume_cursor: self.provider_thread_id.borrow().as_deref().map(state::resume_cursor),
            active_turn_id: self.active_turn_id.borrow().clone(),
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.borrow().clone(),
            last_error: self.last_error.borrow().clone(),
        }
    }

    /// Whether the session is neither stopped nor failed.
    pub fn is_live(&self) -> bool {
        !matches!(self.status.get(), ProviderSessionStatus::Stopped | ProviderSessionStatus::Error)
    }

    /// A profile thread's own catalog (`AgentAdapter::session_catalog`): the skills its last start listed minus the ones it switched off, and
    /// the host's own Codex commands (Codex has no command catalogue). `None` for a Global thread, before the listing, or once the session is
    /// gone.
    pub fn catalog(&self) -> Option<SessionCatalog> {
        let skills = self.profile_skills.borrow().clone()?;
        self.is_live().then(|| SessionCatalog { slash_commands: CODEX_SLASH_COMMANDS.clone(), skills })
    }
}

#[cfg(test)]
#[path = "session_test.rs"]
mod session_test;
