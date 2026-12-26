//! Port of apps/daemon/src/agent-host/adapters/grok/session.ts
//!
//! Grok adapter: one `grok agent stdio` child per thread (spec §3.1, §4.1, §4.5 Grok). Ported from T3 Code (MIT):
//! `apps/server/src/provider/Layers/GrokAdapter.ts` and `apps/server/src/provider/acp/AcpSessionRuntime.ts`.
//!
//! The session owns the child, the ACP peer, the normaliser and the turn machinery. Everything that must not outlive the process is settled
//! here before `session.exited` is emitted (§3.1).
//!
//! **Shared state.** The session is an `Rc<GrokSession>`; each piece of its state is its own `Cell` or `RefCell`, copied out before any
//! callback, event or `.await`: `emit`, the wake host and a settled card all re-enter it. A call that answers a [`Promise`] has done
//! everything up to its first wait when it returns, and runs to its end whether or not the promise is awaited.
use super::acp::connection::{AcpClientInfo, AcpConnection};
use super::box_launch::GrokBoxLaunch;
use super::launch::GROK_EXTRA_ENV;
use super::profile_launch::GrokProfileSpawn;
use super::prompt_queue::{CliPrompt, GrokWakes, WakeHost, WakeOptions};
use indexmap::{IndexMap, IndexSet};
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::xai::XaiAskUserQuestionParams;
use orq_adapter_grok_1::agent_host::adapters::grok::acp::peer::AcpFrameDirection;
use orq_adapter_grok_1::agent_host::adapters::grok::plan::PlanPathHost;
use orq_adapter_grok_2::agent_host::adapters::grok::normalize::{GrokNormalizer, GrokTurnOutcome};
use orq_adapter_grok_2::agent_host::adapters::grok::normalizer_state::{GrokEventStamp, GrokNormalizerDeps};
use orq_adapter_grok_2::agent_host::adapters::grok::session_tools::GrokSessionToolsLaunch;
use orq_adapters_1::agent_host::adapters::attachment_lines::AttachmentPathLine;
use orq_adapters_1::agent_host::adapters::mcp_app_capture::{
    MCP_APP_READ_CACHE_MS, MCP_APP_TOOLS_CACHE_MS, McpAppFrameHold, McpAppSessionCache, McpAppSnapshotStore,
};
use orq_agent_host_boxes_1::agent_host::adapter::{
    AdapterLogger, AdapterMcpTool, McpAppCallToolInput, McpAppReadResourceInput, McpAppResourceContents, ResolveAttachmentPath, StoreAttachment,
};
use orq_agent_host_boxes_1::agent_host::boxes::BoxLaunch;
use orq_agent_host_session_tools_1::agent_host::support::spawn::ChildExitReason;
use orq_agent_host_support_2::agent_host::support::leftover_processes::RecordedSession;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHome, AgentGoal, ApprovalDecision, CanonicalRequestType, InteractionMode, McpAppCallToolResult, McpAppReference, ModelSelection,
    ProviderSession, ProviderSessionStatus, ProviderThreadTurnSnapshot, RuntimeEvent, RuntimeMode, SlashCommand,
};
use rt::{Env, LocalBoxFuture, Promise, Result, json};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// How many settled turns `turns` remembers.
const MAX_RECORDED_TURNS: usize = 200;

/// Ids the CLI gives requests it sends ITSELF and answers on our stdout: a subagent's child session reloading its skills and workflows
/// answered `{"id": "skills-reload", …}` four times and `"workflows-reload"` once (fixture 15's spawn; the later captures' spawns sent none).
/// The peer drops a reply carrying one structurally (`AcpPeerOptions::agent_own_reply_ids`); any other stray reply still warns.
const CLI_OWN_REPLY_IDS: [&str; 2] = ["skills-reload", "workflows-reload"];

const GROK_RESUME_SCHEMA_VERSION: i64 = 1;

/// An app's tool call or resource read: as long as a tool may take, never unbounded.
const MCP_APP_REQUEST_MS: i64 = 120_000;

/// boxes: the ACP auth method that runs the auth provider command (grok 1.0.46).
const GROK_BOX_AUTH_METHOD_ID: &str = "grok.com";
/// boxes: the sign-in asks the broker, which may refresh the account first.
const GROK_BOX_AUTH_TIMEOUT_MS: i64 = 90_000;

/// The helpers' grace at the host's teardown (SIGTERM, then SIGKILL this long after) where every other end gives them `spawn.rs`'s 2 s. The
/// host's process entry exits 3 s after a SIGTERM whatever its stop is still doing, and the sweep starts only once the CLI is gone (the
/// captured CLI exits on SIGTERM at once, fixture 14): with 2 s, a helper that ignores SIGTERM was killed some 2.4 s into the stop, a hair
/// inside the backstop. A CLI that ignores SIGTERM itself spends its own 2 s grace first, and the backstop can then cut the helpers' SIGKILL.
const HOST_TEARDOWN_SWEEP_GRACE_MS: i64 = 1_000;

/// `{schemaVersion: 1, sessionId}`: the only thing persisted for resume (§4.1).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GrokResumeCursor {
    #[serde(with = "rt::serde_ext::int")]
    pub schema_version: i64,
    pub session_id: String,
}
impl GrokResumeCursor {
    fn of(session_id: impl Into<String>) -> Self {
        Self { schema_version: GROK_RESUME_SCHEMA_VERSION, session_id: session_id.into() }
    }
}

/// [`GrokSessionOptions::persist_task_sessions`]: `(launch_id, sessions)`.
pub type PersistTaskSessions = Rc<dyn Fn(&str, Vec<RecordedSession>) -> LocalBoxFuture<'static, Result<()>>>;

/// What a [`GrokSession`] runs on.
pub struct GrokSessionOptions {
    pub thread_id: String,
    pub cwd: String,
    pub home: AccountHome,
    pub runtime_mode: RuntimeMode,
    /// An Agent Profile thread's spawn additions (`profile_launch.rs`): env over the Global one and the `agent` subcommand's options. Absent
    /// for a Global thread.
    pub profile_spawn: Option<GrokProfileSpawn>,
    pub model_selection: ModelSelection,
    /// Where this process compacts, when the user set it (`launch.rs`, `GROK_AUTO_COMPACT_ENV`).
    pub auto_compact_percent: Option<i64>,
    /// A cursor that fails its shape check means "no resume", **never** an error.
    pub resume_cursor: Option<Value>,
    /// The goal the thread shows (goals §5.3). The load's replayed goal is compared with it once, and live goal frames against what it becomes.
    pub known_goal: Option<AgentGoal>,
    /// The clock the goal `progress` throttle reads (goals §6). Default `Date.now`.
    pub now: Option<Rc<dyn Fn() -> i64>>,
    pub command: String,
    pub env: Env,
    pub client_info: AcpClientInfo,
    pub emit: Rc<dyn Fn(RuntimeEvent)>,
    pub stamp: Rc<dyn Fn() -> GrokEventStamp>,
    pub uuid: Rc<dyn Fn() -> String>,
    pub log_raw: Rc<dyn Fn(AcpFrameDirection, &Value)>,
    pub logger: Rc<dyn AdapterLogger>,
    pub home_dirs: Vec<String>,
    /// A host-owned directory for this thread's config overlay.
    pub overlay_dir: String,
    /// The child is gone and this session is finished: TS hands the thread id, here the session itself (`thread_id` is on it), so the adapter
    /// can tell it from a later one of the thread. Without it a crashed child leaves a dead session in the adapter's map, so `has_session`
    /// stays true and `list_sessions()` keeps reporting it to the §3.3 reconcile (Q1 #30).
    pub on_closed: Option<Rc<dyn Fn(&Rc<GrokSession>)>>,
    /// Remember this launch's task sessions for a later user end (the thread's `leftover-work.json`, `support/leftover_work.rs`): called
    /// whenever the CLI reports new work and at an end that leaves it running. Best-effort.
    pub persist_task_sessions: Option<PersistTaskSessions>,
    /// The thread's `orquester` session-tool server (design 2026-10-14 §1.2), present only when a toolkit is registered. `session_tools.rs`.
    pub session_tools: Option<GrokSessionToolsLaunch>,
    /// Stores an MCP App's snapshot as a thread attachment (spec 2026-10-14 §3, `AdapterContext::store_attachment`). Without it no app is
    /// captured.
    pub store_attachment: Option<StoreAttachment>,
    /// Whether a remembered snapshot is still the thread's (`AdapterContext::resolve_attachment_path`).
    pub resolve_attachment_path: Option<ResolveAttachmentPath>,
    /// The adapter's stored MCP App snapshots, so an unchanged document is stored once per thread.
    pub mcp_app_snapshots: Option<Rc<McpAppSnapshotStore>>,
    /// boxes (spec 2026-10-19 §8.5, `box_launch.rs`): the CLI runs in this box. `command`, `cwd` and `env` above are then the BOX's; the
    /// overlay is written into the box; the session tools and the host-run MCP servers ride the bridge. Its child has no local pid, so the
    /// leftover sweeps find nothing of it on this machine and skip it.
    pub box_: Option<GrokBoxLaunch>,
}

rt::string_enum! {
    /// Why a session ended without the user: what the closing row of work left running names.
    pub enum GrokSessionEndCause { Restart = "restart", Host = "host" }
}

/// [`GrokSession::send_turn`]'s input.
#[derive(Clone, Debug, PartialEq)]
pub struct GrokSendTurnInput {
    pub text: String,
    /// They reach the agent as PATHS, not bytes: `promptCapabilities.image` is **false** on this CLI. Of TS's `{id, name, path, mimeType}`
    /// only these two are read.
    pub attachments: Vec<AttachmentPathLine>,
    pub model_selection: Option<ModelSelection>,
    pub interaction_mode: InteractionMode,
}
impl GrokSendTurnInput {
    /// A turn of `text` alone, in the default mode.
    pub fn text(text: impl Into<String>) -> Self {
        Self { text: text.into(), attachments: Vec::new(), model_selection: None, interaction_mode: InteractionMode::Default }
    }
}

/// [`GrokSession::send_turn`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrokSendTurnResult {
    pub turn_id: String,
    pub resume_cursor: GrokResumeCursor,
}

/// [`GrokSession::stop`]'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GrokStopOptions {
    /// The user ended the session (the session stop command, a closed tab): the work its agent left running goes with it.
    pub ended_by_user: bool,
    /// Whose end it is otherwise. Default: `restart`.
    pub cause: Option<GrokSessionEndCause>,
}

/// [`GrokSession::inspect_target`]'s answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GrokInspectTarget {
    pub env: Env,
    pub cwd: String,
}

/// How a parked approval is settled.
enum ApprovalAnswer {
    /// The user's.
    Decision(ApprovalDecision),
    /// Nobody's: `cancel` to the CLI, and a row marked `withdrawn` ("Request cancelled").
    Withdrawn,
}

/// A parked card. Settling it, with the user's answer or withdrawn by nobody's (a Stop, a steer, the session's stop, the exit), emits its ONE
/// resolution row there and then and answers the CLI; the handler awaiting it emits nothing.
#[derive(Clone)]
struct PendingApproval {
    request_type: CanonicalRequestType,
    settle: Rc<dyn Fn(ApprovalAnswer)>,
}

/// A parked question; settled as a [`PendingApproval`] is.
#[derive(Clone)]
struct PendingUserInput {
    params: Rc<XaiAskUserQuestionParams>,
    /// The turn its rows ride, stamped once (TS `questionTurnId`); `None` for none.
    turn_id: Option<String>,
    /// The answers, or `None` for nobody's: `cancelled` to the CLI, and a row marked `withdrawn` ("Question cancelled").
    settle: Rc<dyn Fn(Option<Map<String, Value>>)>,
}

/// The open turn, shared: what settles it holds it across the settling.
struct ActiveTurn {
    turn_id: String,
    /// The generation of the prompt that is allowed to settle this turn. **Mutable on purpose**: a steer supersedes the in-flight prompt, so the
    /// turn must move to the new generation or the CANCELLED prompt settles it and the steered answer is discarded (R4 #1 / Q1 #4).
    epoch: Cell<i64>,
    /// Set once the provider's own prompt id is known.
    provider_prompt_id: RefCell<Option<String>>,
    settled: Cell<bool>,
    interrupted: Cell<bool>,
    outcome: RefCell<Option<GrokTurnOutcome>>,
    /// The CLI's own prompt this turn stands for (a wake), settled by that prompt's `turn_completed`, since no RPC of ours answers it. Cleared
    /// when a steer takes the turn over.
    wake_prompt_id: RefCell<Option<String>>,
    /// The account failure its stop reason named was reported (once, whichever frame said it first).
    account_failure_reported: Cell<bool>,
}

/// How the CLI ended while its session was still opening.
#[derive(Clone)]
struct ExitBeforeOpen {
    reason: ChildExitReason,
    stderr_tail: String,
}

/// One live `grok agent stdio` child.
pub struct GrokSession {
    pub thread_id: String,
    me: Weak<GrokSession>,
    options: GrokSessionOptions,
    normalizer: Rc<GrokNormalizer>,
    connection: RefCell<Option<Rc<AcpConnection>>>,

    acp_session_id: RefCell<String>,
    agent_version: RefCell<Option<String>>,
    context_window: Cell<Option<i64>>,
    status: Cell<ProviderSessionStatus>,
    created_at: String,
    updated_at: RefCell<String>,
    last_error: RefCell<Option<String>>,
    stopped: Cell<bool>,
    /// The starttime each background shell's process was first seen with ([`Self::background_task_live`]).
    shell_processes: RefCell<IndexMap<String, i64>>,
    host_initiated_stop: Cell<bool>,
    /// This launch's value of `AGENT_LAUNCH_ENV_VAR`, on the CLI's launch env and so on everything it starts: how its leftovers are found once
    /// it is gone ([`Self::stop_leftovers`]). Random, never the injectable `uuid`: it names real processes, and a deterministic test id shared
    /// by two test files running at once would let one stop the other's.
    launch_id: String,
    /// The sessions of the CLI's own per-session HELPERS (its children while its session opens, which are its MCP servers, fixture 31), by
    /// session id, recorded while it lived. Swept at every end.
    helper_sessions: RefCell<IndexMap<i64, RecordedSession>>,
    /// The sessions of the CLI's later children (its shells, the dev servers they started), recorded while the CLI still lives. Swept only when
    /// the USER ends the session ([`Self::stop`]), by a sweep of their own.
    task_sessions: RefCell<IndexMap<i64, RecordedSession>>,
    /// The sweep of the helpers this launch left running, once started: the exit and a stop share it.
    leftovers: RefCell<Option<Promise<()>>>,
    /// The helpers' SIGTERM grace, when not `spawn.rs`'s: the host's teardown.
    sweep_grace_ms: Cell<Option<i64>>,
    /// The sweep of the user's work, once started. Its own, never the helpers': a CLI that exits in the middle of the user's stop starts the
    /// helpers' sweep from its exit, and a stop that reused it left the work running.
    task_leftovers: RefCell<Option<Promise<()>>>,
    /// The user is ending the session: an exit in the middle of it leaves nothing running to say so of.
    ending_by_user: Cell<bool>,
    /// Recordings of the user's work as the CLI reports it, one at a time.
    task_recording: RefCell<Promise<()>>,
    /// Recordings of the CLI's helpers while its session opens, off its own reports of its MCP servers booting, one at a time; the helpers'
    /// sweep waits for them.
    helper_recording: RefCell<Promise<()>>,
    /// `session.started` went out. Until then the session has no life of its own to report: an open that fails is reported by `start`'s error,
    /// which the host writes, and its CLI's exit adds no row.
    announced: Cell<bool>,
    /// How the CLI ended while its session was still opening: the open's error names it.
    exit_before_open: RefCell<Option<ExitBeforeOpen>>,
    /// The self-resolved-approvals advisory is said once per session.
    self_resolve_advised: Cell<bool>,
    /// `<server>\u{0}<status>` of every MCP failure already reported, until the server is ready again.
    mcp_warned: RefCell<IndexSet<String>>,

    current_model_id: RefCell<Option<String>>,
    current_reasoning_effort: RefCell<Option<String>>,
    /// `session/set_model` requests the CLI refused (`-32602`), by model and effort. The session keeps the CLI's own model then, and every
    /// later turn carries the same selection, so each would ask, and warn, again. Asked once per session; a timeout is not a refusal.
    refused_models: RefCell<IndexSet<String>>,

    pending_approvals: RefCell<IndexMap<String, PendingApproval>>,
    pending_user_inputs: RefCell<IndexMap<String, PendingUserInput>>,
    session_grants: RefCell<IndexSet<String>>,

    active_turn: RefCell<Option<Rc<ActiveTurn>>>,
    recorded_turns: RefCell<Vec<ProviderThreadTurnSnapshot>>,
    epoch: Cell<i64>,

    /// The CLI's prompt queue, the turns its own prompts get and the frames that wait for them.
    wakes: GrokWakes,

    /// The tail of a serial queue: one mutating command at a time per thread (§3.1).
    lock: RefCell<Promise<()>>,

    /// MCP Apps (spec 2026-10-14 §3): while an app's resource is read for a completed call, every later frame, and the prompt's own answer,
    /// waits here, so the call's row, with its app, keeps its place ahead of the reply and the turn's end. Outside `wakes`: a frame it replays
    /// goes through the wake gate as it would have.
    frames: Rc<McpAppFrameHold>,
    /// An app's snapshot by server + URI, reused for a while without pausing the stream again.
    app_reads: McpAppSessionCache<McpAppReference>,
    /// The CLI's MCP servers and their tools for an app's requests; dropped when the CLI says they changed.
    app_tools: McpAppSessionCache<Value>,
}

/// The session as [`GrokWakes`]' host.
struct SessionWakeHost(Weak<GrokSession>);
impl WakeHost for SessionWakeHost {
    fn turn_open(&self) -> bool {
        self.0.upgrade().is_some_and(|session| session.has_active_turn())
    }
    fn open_turn(&self, prompt: &CliPrompt) {
        if let Some(session) = self.0.upgrade() {
            session.open_wake_turn(prompt);
        }
    }
    fn emit(&self, events: Vec<RuntimeEvent>) {
        if let Some(session) = self.0.upgrade() {
            session.emit_all(events);
        }
    }
    fn note_prompt(&self, prompt_id: &str) {
        if let Some(session) = self.0.upgrade() {
            session.note_prompt_id(Some(prompt_id));
        }
    }
    fn debug(&self, message: &str, detail: Value) {
        if let Some(session) = self.0.upgrade() {
            session.options.logger.debug(message, Some(detail.into()));
        }
    }
}

impl GrokSession {
    /// `new GrokSession(options)`: nothing is started. Draws one `stamp` for `created_at`, then the normaliser's one `uuid`.
    pub fn new(options: GrokSessionOptions) -> Rc<Self> {
        let launch_id = rt::crypto::random_uuid();
        let created_at = (options.stamp)().created_at;
        Rc::new_cyclic(|me: &Weak<Self>| {
            let normalizer = Rc::new(GrokNormalizer::new(
                GrokNormalizerDeps {
                    thread_id: options.thread_id.clone(),
                    stamp: options.stamp.clone(),
                    uuid: options.uuid.clone(),
                    active_turn_id: {
                        let me = me.clone();
                        Rc::new(move || me.upgrade().and_then(|session| session.active_turn().map(|turn| turn.turn_id.clone())))
                    },
                    plan_host: PlanPathHost { platform: rt::process::platform().to_owned(), env: options.env.clone() },
                    launch_nonce: launch_id[..8].to_owned(),
                    known_goal: options.known_goal.clone(),
                    now: options.now.clone(),
                    debug: {
                        let logger = options.logger.clone();
                        Some(Rc::new(move |message, detail| logger.debug(message, detail.map(|detail| detail.clone().into()))))
                    },
                },
                "pending",
            ));
            let wakes = GrokWakes::new(
                normalizer.clone(),
                Rc::new(SessionWakeHost(me.clone())),
                WakeOptions {
                    parent_session_id: {
                        let me = me.clone();
                        Rc::new(move || me.upgrade().map(|session| session.session_id()).unwrap_or_default())
                    },
                },
            );
            let frames = {
                let logger = options.logger.clone();
                McpAppFrameHold::new(move |error| logger.error("grok: a held frame failed", Some((&error).into())))
            };
            Self {
                thread_id: options.thread_id.clone(),
                me: me.clone(),
                normalizer,
                connection: RefCell::default(),
                acp_session_id: RefCell::default(),
                agent_version: RefCell::default(),
                context_window: Cell::default(),
                status: Cell::new(ProviderSessionStatus::Starting),
                updated_at: RefCell::new(created_at.clone()),
                created_at,
                last_error: RefCell::default(),
                stopped: Cell::default(),
                shell_processes: RefCell::default(),
                host_initiated_stop: Cell::default(),
                launch_id,
                helper_sessions: RefCell::default(),
                task_sessions: RefCell::default(),
                leftovers: RefCell::default(),
                sweep_grace_ms: Cell::default(),
                task_leftovers: RefCell::default(),
                ending_by_user: Cell::default(),
                task_recording: RefCell::new(Promise::resolved(())),
                helper_recording: RefCell::new(Promise::resolved(())),
                announced: Cell::default(),
                exit_before_open: RefCell::default(),
                self_resolve_advised: Cell::default(),
                mcp_warned: RefCell::default(),
                current_model_id: RefCell::default(),
                current_reasoning_effort: RefCell::default(),
                refused_models: RefCell::default(),
                pending_approvals: RefCell::default(),
                pending_user_inputs: RefCell::default(),
                session_grants: RefCell::default(),
                active_turn: RefCell::default(),
                recorded_turns: RefCell::default(),
                epoch: Cell::default(),
                wakes,
                lock: RefCell::new(Promise::resolved(())),
                frames,
                app_reads: McpAppSessionCache::new(MCP_APP_READ_CACHE_MS),
                app_tools: McpAppSessionCache::new(MCP_APP_TOOLS_CACHE_MS),
                options,
            }
        })
    }

    // Getters

    /// The session as the host lists it.
    pub fn summary(&self) -> ProviderSession {
        let session_id = self.session_id();
        ProviderSession {
            thread_id: self.thread_id.clone(),
            status: self.status.get(),
            runtime_mode: self.options.runtime_mode,
            cwd: Some(self.options.cwd.clone()),
            model: self.current_model_id.borrow().clone(),
            resume_cursor: (!session_id.is_empty()).then(|| json::to_value(&GrokResumeCursor::of(session_id))),
            active_turn_id: self.active_turn().map(|turn| turn.turn_id.clone()),
            created_at: self.created_at.clone(),
            updated_at: self.updated_at.borrow().clone(),
            last_error: self.last_error.borrow().clone(),
        }
    }

    /// The ACP session's id; `""` until the CLI opened it.
    pub fn session_id(&self) -> String {
        self.acp_session_id.borrow().clone()
    }

    /// boxes: the box launch this session's CLI runs under; `None` on this machine.
    pub fn box_launch(&self) -> Option<Rc<BoxLaunch>> {
        self.options.box_.as_ref().map(|launch| launch.launch.clone())
    }

    /// The CLI's version, as its handshake said.
    pub fn version(&self) -> Option<String> {
        self.agent_version.borrow().clone()
    }

    /// The commands of the last `available_commands_update`.
    pub fn slash_commands(&self) -> Vec<SlashCommand> {
        self.normalizer.slash_commands()
    }

    /// The env and cwd a `grok inspect` needs to see what THIS session loads (its home, its profile).
    pub fn inspect_target(&self) -> GrokInspectTarget {
        let mut env = self.options.env.clone();
        env.extend(GROK_EXTRA_ENV.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())));
        if let Some(spawn) = &self.options.profile_spawn {
            env.extend(spawn.env.clone());
        }
        GrokInspectTarget { env, cwd: self.options.cwd.clone() }
    }

    /// Whether the session ended: stopped, or its CLI gone.
    pub fn is_stopped(&self) -> bool {
        self.stopped.get()
    }

    /// Whether a turn is open and unsettled.
    pub fn has_active_turn(&self) -> bool {
        self.active_turn().is_some_and(|turn| !turn.settled.get())
    }

    /// The provider-side turn snapshot (§4.1). Grok exposes no transcript RPC and `session/load` replays only a fraction of the history, so
    /// this is the replayed history first, then what the session itself observed: one opaque item per settled turn, carrying the provider's own
    /// prompt id and stop reason. Bounded, because a long-lived session must not grow this without limit.
    pub fn turns(&self) -> Vec<ProviderThreadTurnSnapshot> {
        let mut turns = self.normalizer.history_turns();
        turns.extend(self.recorded_turns.borrow().iter().cloned());
        turns
    }

    // MCP Apps (spec 2026-10-14 §3), through the CLI's own MCP client (`mcp_apps.rs` has the evidence for each method). Refused with
    // `McpAppSessionUnavailableError` once the session stopped or before it opened: an app never starts one.

    /// One server's tools. One listing answers every server, for a while.
    pub fn mcp_list_tools(self: &Rc<Self>, server: &str) -> Promise<Result<Vec<AdapterMcpTool>>> {
        todo!()
    }

    /// An app's tool call.
    pub fn mcp_call_tool(self: &Rc<Self>, input: McpAppCallToolInput) -> Promise<Result<McpAppCallToolResult>> {
        todo!()
    }

    /// An app's resource read.
    pub fn mcp_read_resource(self: &Rc<Self>, input: McpAppReadResourceInput) -> Promise<Result<McpAppResourceContents>> {
        todo!()
    }

    // Lifecycle

    /// Write the config overlay, spawn the CLI, shake hands, open (or load) the session and announce it (`session.started`, …). A failure is
    /// the whole report of an open that failed: whatever failed, the CLI goes with it, and what it had started is swept.
    pub fn start(self: &Rc<Self>) -> Promise<Result<()>> {
        todo!()
    }

    /// The user is ending this session, and the host is about to answer its cards: a card's cancel can end the CLI before [`Self::stop`] runs,
    /// and a CLI that is gone gets no stop at all. So now, while it lives: record the sessions its children lead as its work (as helpers while
    /// it opens), remember them for the end's sweep, and mark the end as the user's: an exit in between closes its work `stopped`, with no
    /// "Left running…", and sweeps it.
    pub fn prepare_user_end(self: &Rc<Self>) -> Promise<()> {
        todo!()
    }

    /// Host-initiated stop. Idempotent: a session that already ended still waits for its sweep. `ended_by_user`: the work its agent left
    /// running goes with it; any other stop leaves that work running, says so on its closing row and remembers its sessions for the user's next
    /// end ([`GrokSessionOptions::persist_task_sessions`]).
    pub fn stop(self: &Rc<Self>, options: GrokStopOptions) -> Promise<Result<()>> {
        todo!()
    }

    /// Every sweep this end calls for: the helpers' ([`Self::stop_leftovers`]), and the user's work when the user is ending the session. What
    /// the adapter's teardown waits for once the CLI is gone.
    pub fn sweep_leftovers(self: &Rc<Self>) -> Promise<()> {
        todo!()
    }

    /// Stop what this launch left running once the CLI is gone, by the rule a deploy must never kill running work.
    ///
    /// The CLI starts its MCP servers and background shells in sessions of their own (Grok fixtures README observation 48), so the group signal
    /// of the connection's stop reaches the CLI alone and they are reparented to init when it goes. Found by the launch marker they inherited in
    /// the sessions recorded while the CLI lived (`support/leftover_processes.rs`; Linux-only, a no-op elsewhere), two kinds are swept
    /// differently:
    ///
    /// - **The CLI's own helpers** (its MCP servers) at EVERY end: a restart, the host's teardown, the CLI's own exit, the user's stop. They are
    ///   pure per-session leaks. The host's teardown waits for this sweep, and gives them a 1 s grace.
    /// - **The user's work** (the shells the agent ran, the dev servers they started) ONLY when the user ends the session, by a sweep of its own;
    ///   this one sweeps the helpers alone, and an exit in the middle of the user's end starts both ([`Self::sweep_leftovers`]). A dev server
    ///   started in a Grok chat must survive every deploy after it; so must a thread's restart, and at a crash nobody ended anything. It runs on
    ///   then as a marked orphan, listed and killable in Settings → System.
    ///
    /// Before the session is announced every child is a helper: nothing of the user's has run yet. They are recorded as the CLI reports its MCP
    /// servers booting, and the sweep waits for a recording in flight. A sweep that finds nothing recorded is not kept, so a later call sweeps
    /// what a recording landed since. Idempotent once it found any.
    pub fn stop_leftovers(self: &Rc<Self>) -> Promise<()> {
        todo!()
    }

    // Cards

    /// Answer a parked approval card. Fails when none is pending under that id.
    pub fn respond_to_approval(&self, request_id: &str, decision: ApprovalDecision) -> Result<()> {
        todo!()
    }

    /// Answer a parked question. Fails when none is pending under that id.
    pub fn respond_to_user_input(&self, request_id: &str, answers: Map<String, Value>) -> Result<()> {
        todo!()
    }

    /// Nobody's answer, the host's cancel (a Stop, the session's stop, a closed tab): `cancelled` to the CLI and one `withdrawn` row, exactly
    /// what this session's own teardown does to a card. Fails when none is pending under that id.
    pub fn withdraw_user_input(&self, request_id: &str) -> Result<()> {
        todo!()
    }

    // Turns

    /// Send one turn.
    ///
    /// **Steering is cancel-then-send, not injection.** Two overlapping `session/prompt` calls are both accepted and the second is **queued**,
    /// not interleaved: in `08-steering-second-prompt.ndjson` the model finished counting to 20 before it answered "stop counting". §4.1 promises
    /// that a `send_turn` during a live turn reuses the turn id and reaches the running loop, and the only way to honour that on this protocol is
    /// to settle the open requests, send `session/cancel`, and then prompt again under the same turn id.
    pub fn send_turn(self: &Rc<Self>, input: GrokSendTurnInput) -> Promise<Result<GrokSendTurnResult>> {
        todo!()
    }

    /// Stop. **Turn-scoped**: a Stop naming a turn that is no longer the active one is a no-op, so it cannot kill the next turn. Without a
    /// `turn_id` and with no turn running it is session-scoped (§6.2): it stops the background work the CLI can still be told to stop and closes
    /// its rows.
    ///
    /// Ordering is the contract (§4.1): every pending approval and user input is settled as `cancel` FIRST, then `session/cancel` goes out, then
    /// the calls it cut are closed on the turn (the CLI answers none of them), then the turn is settled.
    pub fn interrupt(self: &Rc<Self>, turn_id: Option<&str>) -> Promise<Result<()>> {
        todo!()
    }

    /// Whether a background task this session reported still runs: a shell by its own process (the pid the CLI's `BackgroundTaskStarted` named),
    /// `Some(false)` once its end was written or this session ended, `None` for a subagent (it runs inside the CLI: its rows' own
    /// `livenessTtlMs` bounds it), a shell with no pid, and every task of a box launch (its processes are in the box).
    pub fn background_task_live(&self, task_id: &str) -> Option<bool> {
        todo!()
    }

    // What the wakes call

    fn active_turn(&self) -> Option<Rc<ActiveTurn>> {
        self.active_turn.borrow().clone()
    }

    /// A turn for the CLI's own prompt: no RPC; [`GrokWakes`] re-arms the monitors it carries lines of and hands back the frames held for it.
    fn open_wake_turn(&self, prompt: &CliPrompt) {
        todo!()
    }

    /// Resolve the provider's own prompt id for the active turn, keyed on `_meta.promptId`, which **every** `session/update` carries (README
    /// 19), not on the prompt TEXT. The FIRST id seen for a turn wins, so a steer keeps reporting the prompt that actually produced the answer.
    fn note_prompt_id(&self, prompt_id: Option<&str>) {
        todo!()
    }

    /// Emit in order, noting each row of new user work.
    fn emit_all(&self, events: Vec<RuntimeEvent>) {
        todo!()
    }
}
