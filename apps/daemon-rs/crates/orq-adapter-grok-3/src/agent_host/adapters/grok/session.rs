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
use super::acp::connection::{AcpClientInfo, AcpConnection, AcpConnectionOptions, AcpHandshakeInput, AcpSpawnChild};
use super::box_launch::GrokBoxLaunch;
use super::launch::{
    GROK_AUTH_PROVIDER_COMMAND_ENV, GROK_AUTO_COMPACT_ENV, GROK_CONFIG_PATH_ENV, GROK_EXTRA_ENV, GrokModelState, GrokOverlayOptions,
    auto_approves_edits, auto_approves_everything, expects_approval_cards, grok_config_advisory, grok_spawn_args, meets_minimum_grok_version,
    render_grok_overlay_config, resolve_grok_model_update, version_gate_message, write_grok_overlay_config,
};
use super::mcp_apps::{
    GROK_MCP_CALL_METHOD, GROK_MCP_LIST_METHOD, GROK_MCP_READ_RESOURCE_METHOD, GROK_MCP_TOOLS_CHANGED_METHOD, grok_call_tool_result,
    grok_mcp_app_call_of, grok_mcp_tools, grok_resource_contents, with_grok_mcp_app,
};
use super::permissions::{approval_grant_key, is_edit_approval, permission_detail, permission_request_type, select_permission_option_id};
use super::profile_launch::{GrokProfileSpawn, with_agent_options};
use super::prompt_queue::{CliPrompt, GrokWakes, WakeHost, WakeOptions, is_parent_session_id};
use super::questions::answers_to_xai_response;
use indexmap::{IndexMap, IndexSet};
use orq_adapter_grok_1::agent_host::adapters::grok::acp::errors::{ACP_ERROR_CODES, AcpRpcError, acp_failure_reason, classify_acp_error};
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::schema::{InitializeResponse, McpServer, RequestPermissionRequest};
use orq_adapter_grok_1::agent_host::adapters::grok::acp::generated::xai::{
    XAI_EXTENSION_NOTIFICATIONS, XAI_EXTENSION_REQUESTS, XaiAskUserQuestionParams,
};
use orq_adapter_grok_1::agent_host::adapters::grok::acp::peer::{AcpFrameDirection, AcpPeer, AcpRequestContext, AcpRequestOptions};
use orq_adapter_grok_1::agent_host::adapters::grok::goal::GrokSessionOpened;
use orq_adapter_grok_1::agent_host::adapters::grok::plan::{PlanPathHost, XAI_EMPTY_PLAN_MARKDOWN, XAI_EXIT_PLAN_FEEDBACK};
use orq_adapter_grok_1::agent_host::adapters::grok::usage::{parse_prompt_result_usage, parse_xai_usage};
use orq_adapter_grok_1::agent_host::adapters::grok::xai_meta::{agent_version_of, context_window_from_model_state, model_state_of, prompt_id_of};
use orq_adapter_grok_2::agent_host::adapters::grok::background_tasks::BackgroundTaskRun;
use orq_adapter_grok_2::agent_host::adapters::grok::normalize::{
    ACP_RAW_SOURCE, GrokNormalizer, GrokRequestOpened, GrokRequestResolved, GrokStopNotes, GrokTurnOutcome, GrokUserInputRequested, RidingTurn,
    XAI_RAW_SOURCE,
};
use orq_adapter_grok_2::agent_host::adapters::grok::normalizer_state::{GrokEventStamp, GrokNormalizerDeps};
use orq_adapter_grok_2::agent_host::adapters::grok::session_tools::{
    GrokSessionToolsLaunch, grok_session_mcp_servers, grok_session_meta, grok_session_tool_name,
};
use orq_adapters_1::agent_host::adapters::attachment_lines::{AttachmentPathLine, append_attachment_path_lines};
use orq_adapters_1::agent_host::adapters::mcp_app_capture::{
    MCP_APP_READ_CACHE_MS, MCP_APP_TOOLS_CACHE_MS, McpAppCaptureContext, McpAppCaptureInput, McpAppFrameHold, McpAppReferenceCall,
    McpAppSessionCache, McpAppSnapshotStore, capture_mcp_app, mcp_app_reference_for_call,
};
use orq_agent_host_boxes_1::agent_host::adapter::{
    AdapterLogger, AdapterMcpTool, LogDetail, McpAppCallToolInput, McpAppReadResourceInput, McpAppResourceContents, McpAppSessionUnavailableError,
    ResolveAttachmentPath, StoreAttachment,
};
use orq_agent_host_boxes_1::agent_host::boxes::{BoxLaunch, BoxSpawnInput};
use orq_agent_host_session_tools_1::agent_host::support::spawn::{ChildExitReason, describe_exit, exit_outcome};
use orq_agent_host_support_1::agent_host::support::stderr::{ClassifiedStderrLine, StderrLineClass};
use orq_agent_host_support_2::agent_host::support::deadline::AGENT_HOST_DEADLINES;
use orq_agent_host_support_2::agent_host::support::leftover_processes::{
    AGENT_LAUNCH_ENV_VAR, LeftoverScope, RecordedSession, StopLeftoversOptions, process_still_running, record_child_sessions,
    stop_leftover_processes,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHome, AgentGoal, ApprovalDecision, InteractionMode, MCP_APP_CAPTURE_TIMEOUT_MS, McpAppCallToolResult, McpAppReference, ModelSelection,
    ProviderSession, ProviderSessionStatus, ProviderThreadTurnSnapshot, RuntimeErrorClass, RuntimeErrorPayload, RuntimeEvent, RuntimeEventBody,
    RuntimeEventRaw, RuntimeEventRawSource, RuntimeFailureReason, RuntimeMode, RuntimeSessionState, RuntimeWarningPayload, SessionExitedPayload,
    SessionStartedPayload, SessionStateChangedPayload, SlashCommand, TaskAgentKind, ThreadStartedPayload, ThreadTokenUsageUpdatedPayload,
    TurnProposedCompletedPayload, TurnStartedPayload,
};
use rt::{Deferred, Env, Error, LocalBoxFuture, Promise, Result, json, str16};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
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

/// Why a session ended: what the closing rows of its work name.
#[derive(Clone, Copy)]
enum EndCause {
    Restart,
    Host,
    Exit,
}
impl From<Option<GrokSessionEndCause>> for EndCause {
    fn from(cause: Option<GrokSessionEndCause>) -> Self {
        match cause {
            Some(GrokSessionEndCause::Host) => Self::Host,
            Some(GrokSessionEndCause::Restart) | None => Self::Restart,
        }
    }
}
impl EndCause {
    fn when(self) -> &'static str {
        match self {
            Self::Restart => "the session restarted",
            Self::Host => "the agent host stopped",
            Self::Exit => "the agent process exited",
        }
    }

    /// The closing rows' lines at an end the user did not choose.
    ///
    /// `ended`: a live `/loop`'s. It lives in the CLI, which such an end stops, where a bare "Stopped" read as the user's doing. (A `/goal` is no
    /// row: it is the thread's goal, `goal.rs`.) `left_running`: a shell's or a monitor's, whose process outlives the end: never a bare "stopped"
    /// for work that runs on.
    fn notes(self) -> GrokStopNotes {
        let when = self.when();
        // Settings → System reads `/proc`: elsewhere it lists nothing to stop.
        let left_running = if rt::process::platform() == "linux" {
            format!("Left running when {when} — stop it from Settings → System.")
        } else {
            format!("Left running when {when}.")
        };
        GrokStopNotes { left_running: Some(left_running), ended: Some(format!("Ended when {when}.")) }
    }
}

/// Whose a recorded session is ([`GrokSession::record_sessions`]).
#[derive(Clone, Copy, PartialEq, Eq)]
enum SessionKind {
    Helpers,
    Tasks,
}

/// The account failure a prompt's stop reason names (workflows §5.4). `rate_limit` is T3's; the binary also names `authentication_failed`
/// among its `StopFailure` reasons (fixtures README observation 50), never captured, since a refused login cannot be recorded without logging
/// the account out.
fn grok_stop_failure(stop_reason: Option<&str>) -> Option<(RuntimeFailureReason, &'static str)> {
    match stop_reason? {
        "rate_limit" => Some((RuntimeFailureReason::UsageLimit, "Grok usage limit reached. Try again later.")),
        "authentication_failed" => {
            Some((RuntimeFailureReason::Auth, "Grok is not logged in: the account's sign-in was refused. Sign it in again."))
        }
        _ => None,
    }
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
type SettleApproval = Rc<dyn Fn(ApprovalAnswer)>;

/// A parked question; settled as a [`SettleApproval`] card is: the answers, or `None` for nobody's: `cancelled` to the CLI, and a row marked
/// `withdrawn` ("Question cancelled").
type SettleUserInput = Rc<dyn Fn(Option<Map<String, Value>>)>;

/// What a held completion's row gets on its way out.
type EventPatch = Rc<dyn Fn(RuntimeEvent) -> RuntimeEvent>;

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
    /// Stopped by the host, or its CLI gone.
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

    pending_approvals: RefCell<IndexMap<String, SettleApproval>>,
    pending_user_inputs: RefCell<IndexMap<String, SettleUserInput>>,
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
        let (session, server) = (self.clone(), server.to_owned());
        rt::spawn(async move {
            // One listing answers every server; `tool-info` then `call-tool` read it back to back.
            let response = match session.app_tools.get("list") {
                Some(response) => response,
                None => {
                    let response = session.app_request(GROK_MCP_LIST_METHOD, json!({}), AGENT_HOST_DEADLINES.probe_ms).await?;
                    session.app_tools.set("list", response.clone());
                    response
                }
            };
            Ok(grok_mcp_tools(&response, &server))
        })
    }

    /// An app's tool call.
    pub fn mcp_call_tool(self: &Rc<Self>, input: McpAppCallToolInput) -> Promise<Result<McpAppCallToolResult>> {
        let McpAppCallToolInput { server, tool, arguments } = input;
        let response =
            self.app_request(GROK_MCP_CALL_METHOD, json!({ "server": server, "tool": tool, "arguments": arguments }), MCP_APP_REQUEST_MS);
        rt::spawn(async move { Ok(grok_call_tool_result(&response.await?)) })
    }

    /// An app's resource read.
    pub fn mcp_read_resource(self: &Rc<Self>, input: McpAppReadResourceInput) -> Promise<Result<McpAppResourceContents>> {
        let McpAppReadResourceInput { server, uri } = input;
        let response = self.app_request(GROK_MCP_READ_RESOURCE_METHOD, json!({ "server": server, "uri": uri }), MCP_APP_REQUEST_MS);
        rt::spawn(async move { Ok(McpAppResourceContents { contents: grok_resource_contents(&response.await?) }) })
    }

    // Lifecycle

    /// Write the config overlay, spawn the CLI, shake hands, open (or load) the session and announce it (`session.started`, …). A failure is
    /// the whole report of an open that failed: whatever failed, the CLI goes with it, and what it had started is swept.
    pub fn start(self: &Rc<Self>) -> Promise<Result<()>> {
        let session = self.clone();
        rt::spawn(async move { session.open().await })
    }

    /// The user is ending this session, and the host is about to answer its cards: a card's cancel can end the CLI before [`Self::stop`] runs,
    /// and a CLI that is gone gets no stop at all. So now, while it lives: record the sessions its children lead as its work (as helpers while
    /// it opens), remember them for the end's sweep, and mark the end as the user's: an exit in between closes its work `stopped`, with no
    /// "Left running…", and sweeps it.
    pub fn prepare_user_end(self: &Rc<Self>) -> Promise<()> {
        let session = self.clone();
        rt::spawn(async move {
            if session.stopped.get() {
                return;
            }
            session.ending_by_user.set(true);
            let recording = session.task_recording.borrow().clone();
            after(recording).await;
            if session.record_sessions(session.child_kind()).await {
                session.persist_task_sessions().await;
            }
        })
    }

    /// Host-initiated stop. Idempotent: a session that already ended still waits for its sweep. `ended_by_user`: the work its agent left
    /// running goes with it; any other stop leaves that work running, says so on its closing row and remembers its sessions for the user's next
    /// end ([`GrokSessionOptions::persist_task_sessions`]).
    pub fn stop(self: &Rc<Self>, options: GrokStopOptions) -> Promise<Result<()>> {
        let session = self.clone();
        rt::spawn(async move {
            if session.stopped.get() {
                session.stop_leftovers().await;
                return Ok(());
            }
            let ended_by_user = options.ended_by_user;
            session.ending_by_user.set(ended_by_user);
            if options.cause == Some(GrokSessionEndCause::Host) {
                // Under the SIGTERM path's backstop: a shorter grace for the helpers.
                session.sweep_grace_ms.set(Some(HOST_TEARDOWN_SWEEP_GRACE_MS));
            }
            // FIRST, before the host path is armed and before anything reaches the CLI (the card's cancel below can end it): every child's
            // session, while the CLI still lives, after any recording already in flight. Once it is gone its children are init's, and only their
            // sessions tie them to it. The user's end has recorded them once already, before the host answered the cards
            // ([`Self::prepare_user_end`]): this adds what came since.
            let recording = session.task_recording.borrow().clone();
            after(recording).await;
            // While the session opens nothing of the user's has run: every child is a helper, the failed-open rule. Recorded as work, a host
            // teardown during the open left the MCP servers running and remembered them as the user's.
            session.record_sessions(session.child_kind()).await;
            if session.stopped.get() {
                // It ended while they were read, and its exit settled the session ([`Self::on_exit`]). The user's work is still the user's to
                // stop, and anyone else's end leaves it running, remembered for the user's.
                session.sweep_at_stop(ended_by_user).await;
                return Ok(());
            }
            // Kept, as at an exit: held frames join the open turn before it settles, the MCP App hold's first, then the wake gate's.
            session.frames.close();
            session.wakes.drop_waiting("the session stops");
            session.stopped.set(true);
            session.host_initiated_stop.set(true);
            session.settle_pending_as_cancelled().await;
            session.emit_all(session.normalizer.fail_open_tools("The session was stopped."));
            let notes = if ended_by_user { GrokStopNotes::default() } else { EndCause::from(options.cause).notes() };
            session.emit_all(session.normalizer.stop_background_tasks(notes));
            if let Some(turn) = session.active_turn().filter(|turn| !turn.settled.get()) {
                turn.settled.set(true);
                let outcome = session.stopped_outcome();
                session.emit_event(session.normalizer.turn_completed(&turn.turn_id, &outcome, None));
                session.active_turn.take();
            }
            let connection = session.connection.borrow().clone();
            if let Some(connection) = connection {
                connection.stop().await;
            }
            // The CLI is gone; what it started outside its process group is not: its helpers at every end, the user's work only at the user's, by
            // a sweep of its own, which a helpers' sweep an exit started cannot stand in for, and remembered at every other end, so a later user
            // end still reaches it.
            session.sweep_at_stop(ended_by_user).await;
            Ok(())
        })
    }

    /// Every sweep this end calls for: the helpers' ([`Self::stop_leftovers`]), and the user's work when the user is ending the session. What
    /// the adapter's teardown waits for once the CLI is gone.
    pub fn sweep_leftovers(self: &Rc<Self>) -> Promise<()> {
        let helpers = self.stop_leftovers();
        let tasks = self.ending_by_user.get().then(|| self.stop_task_leftovers());
        rt::spawn(async move {
            helpers.await;
            if let Some(tasks) = tasks {
                tasks.await;
            }
        })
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
        if self.connection.borrow().is_none() {
            // Never launched: nothing carries the marker.
            return Promise::resolved(());
        }
        if let Some(leftovers) = &*self.leftovers.borrow() {
            return leftovers.clone();
        }
        let (session, recording) = (self.clone(), self.helper_recording.borrow().clone());
        let sweep = rt::spawn(async move {
            after(recording).await;
            let sessions: Vec<RecordedSession> = session.helper_sessions.borrow().values().cloned().collect();
            if sessions.is_empty() {
                // Not kept: `leftovers` is this sweep, as no other starts while one is there.
                session.leftovers.take();
                return;
            }
            let result = stop_leftover_processes(StopLeftoversOptions {
                launch_id: session.launch_id.clone(),
                scope: LeftoverScope { sessions, ..Default::default() },
                grace_ms: session.sweep_grace_ms.get(),
            })
            .await;
            if result.found > 0 {
                session.options.logger.debug("grok: stopped what the agent left running", Some(json::to_value(&result).into()));
            }
        });
        self.leftovers.replace(Some(sweep.clone()));
        sweep
    }

    // Cards

    /// Answer a parked approval card. Fails when none is pending under that id.
    pub fn respond_to_approval(&self, request_id: &str, decision: ApprovalDecision) -> Result<()> {
        let pending = self.pending_approvals.borrow().get(request_id).cloned();
        let settle = pending.ok_or_else(|| Error::new(format!("grok: no pending approval {request_id}")))?;
        settle(ApprovalAnswer::Decision(decision));
        Ok(())
    }

    /// Answer a parked question. Fails when none is pending under that id.
    pub fn respond_to_user_input(&self, request_id: &str, answers: Map<String, Value>) -> Result<()> {
        self.pending_question(request_id)?(Some(answers));
        Ok(())
    }

    /// Nobody's answer, the host's cancel (a Stop, the session's stop, a closed tab): `cancelled` to the CLI and one `withdrawn` row, exactly
    /// what this session's own teardown does to a card. Fails when none is pending under that id.
    pub fn withdraw_user_input(&self, request_id: &str) -> Result<()> {
        self.pending_question(request_id)?(None);
        Ok(())
    }

    // Turns

    /// Send one turn.
    ///
    /// **Steering is cancel-then-send, not injection.** Two overlapping `session/prompt` calls are both accepted and the second is **queued**,
    /// not interleaved: in `08-steering-second-prompt.ndjson` the model finished counting to 20 before it answered "stop counting". §4.1 promises
    /// that a `send_turn` during a live turn reuses the turn id and reaches the running loop, and the only way to honour that on this protocol is
    /// to settle the open requests, send `session/cancel`, and then prompt again under the same turn id.
    pub fn send_turn(self: &Rc<Self>, input: GrokSendTurnInput) -> Promise<Result<GrokSendTurnResult>> {
        let session = self.clone();
        self.serialize(move || async move {
            if session.stopped.get() {
                return Err(Error::new("grok: session is stopped"));
            }
            let steering = session.active_turn().filter(|turn| !turn.settled.get());
            let turn_id = match &steering {
                Some(turn) => turn.turn_id.clone(),
                None => session.new_turn_id(),
            };
            let epoch = session.next_epoch();

            if let Some(turn) = &steering {
                // Move the turn to this generation BEFORE the cancel goes out. The superseded prompt will answer `stopReason:"cancelled"` within
                // milliseconds; without this it still matches `turn.epoch` and ends the turn, and the steered prompt's real result is then dropped
                // because `active_turn` is already gone. A turn the CLI started on its own (a wake) is steered the same way (the CLI's own advice is
                // that "sending a message interrupts the wait and runs your message right away") and becomes this prompt's: the woken prompt's
                // cancelled `turn_completed` must not settle it.
                turn.epoch.set(epoch);
                turn.provider_prompt_id.take();
                turn.wake_prompt_id.take();
                session.settle_pending_as_cancelled().await;
                session.wakes.cancel_ends();
                session.notify_cancel();
                // The superseded prompt's calls: the cancel cut them, and the CLI answers none of them ([`GrokNormalizer::cut_turn_calls`]).
                session.emit_all(session.normalizer.cut_turn_calls("Cancelled: a new message was sent."));
                // The assistant stream re-opens at the steered prompt's DISPATCH, below, not here, so a chunk the cancelled prompt flushes in
                // between still joins its own bubble.
            } else {
                session.open_turn(ActiveTurn::new(turn_id.clone(), epoch));
            }

            if let Some(selection) = &input.model_selection {
                session.apply_model_selection(selection).await;
            }
            session.apply_interaction_mode(input.interaction_mode).await;

            // Attachments reach the agent as PATHS, not bytes: `agentCapabilities.promptCapabilities.image` is **false** on this CLI. A path line is
            // something the agent's own `read_file` tool can act on. The shared helper skips a path the text already names: the composer inserts it
            // at upload time (§7.4).
            let text = append_attachment_path_lines(&input.text, &input.attachments, None);
            if steering.is_some() {
                // Re-open the assistant stream at the steered prompt's DISPATCH: `end_turn` may have closed it, which silently drops every chunk the
                // steered prompt streams. The cancelled prompt's bubble ends where the next prompt's first chunk names a different
                // `_meta.promptId`, so a chunk it flushes after the cancel still joins its own bubble; only a bubble with no prompt id is closed
                // here.
                session.emit_all(session.normalizer.begin_turn());
            }
            let promise = session.peer()?.request(
                "session/prompt",
                Some(json!({ "sessionId": session.session_id(), "prompt": [{ "type": "text", "text": text }] })),
                // No deadline of its own: `session/prompt` legitimately runs for as long as the model works, and the liveness watchdog is what
                // bounds it (§3.1). A fixed timeout here would cancel real work.
                AcpRequestOptions::timeout(0),
            );
            session.track_prompt(turn_id.clone(), epoch, promise);

            Ok(GrokSendTurnResult { turn_id, resume_cursor: GrokResumeCursor::of(session.session_id()) })
        })
    }

    /// Stop. **Turn-scoped**: a Stop naming a turn that is no longer the active one is a no-op, so it cannot kill the next turn. Without a
    /// `turn_id` and with no turn running it is session-scoped (§6.2): it stops the background work the CLI can still be told to stop and closes
    /// its rows.
    ///
    /// Ordering is the contract (§4.1): every pending approval and user input is settled as `cancel` FIRST, then `session/cancel` goes out, then
    /// the calls it cut are closed on the turn (the CLI answers none of them), then the turn is settled.
    pub fn interrupt(self: &Rc<Self>, turn_id: Option<&str>) -> Promise<Result<()>> {
        let (session, turn_id) = (self.clone(), turn_id.map(str::to_owned));
        rt::spawn(async move {
            let Some(turn) = session.active_turn().filter(|turn| !turn.settled.get()) else {
                // §6.2: Stop is SESSION-scoped when the client names no turn. A thread whose turn already settled can still be showing a live
                // background shell or subagent (that is precisely when §7.6 keeps the Stop button up), so an early return here leaves the work
                // running and the client's `stopping` flag stuck, because `backgroundLiveness` never drops to null (R6 #1). Only a turn-scoped
                // Stop naming a turn that is not the active one is a genuine no-op.
                if turn_id.is_none() {
                    session.stop_session_scoped_work().await;
                }
                return Ok(());
            };
            if turn_id.is_some_and(|turn_id| turn.turn_id != turn_id) {
                return Ok(());
            }
            // Marked BEFORE the lock so a settlement queued behind it bails out.
            turn.interrupted.set(true);

            let this = session.clone();
            let stopped = session.serialize(move || async move {
                this.settle_pending_as_cancelled().await;
                this.wakes.cancel_ends();
                this.notify_cancel();
                // The turn's own calls the cancel cut, closed on that turn before it settles: the CLI never answers them (fixtures 05, 23, 31).
                // Work that outlives the turn (a background shell, a subagent's run) is not a call of it ([`GrokNormalizer::cut_turn_calls`]).
                this.emit_all(this.normalizer.cut_turn_calls("Stopped."));
                this.settle_turn(&turn.turn_id, turn.epoch.get(), this.stopped_outcome(), None);
            });
            stopped.await;
            Ok(())
        })
    }

    /// Whether a background task this session reported still runs: a shell by its own process (the pid the CLI's `BackgroundTaskStarted` named),
    /// `Some(false)` once its end was written or this session ended, `None` for a subagent (it runs inside the CLI: its rows' own
    /// `livenessTtlMs` bounds it), a shell with no pid, and every task of a box launch (its processes are in the box).
    pub fn background_task_live(&self, task_id: &str) -> Option<bool> {
        if self.stopped.get() {
            return Some(false);
        }
        match self.normalizer.background_task_run(task_id) {
            BackgroundTaskRun::Ended => Some(false),
            BackgroundTaskRun::Running { pid: Some(pid) } if self.options.box_.is_none() => {
                process_still_running(pid, &mut self.shell_processes.borrow_mut(), task_id)
            }
            _ => None,
        }
    }

    // What the wakes call

    fn active_turn(&self) -> Option<Rc<ActiveTurn>> {
        self.active_turn.borrow().clone()
    }

    /// A turn for the CLI's own prompt: no RPC; [`GrokWakes`] re-arms the monitors it carries lines of and hands back the frames held for it.
    fn open_wake_turn(self: &Rc<Self>, prompt: &CliPrompt) {
        let epoch = self.next_epoch();
        let turn = ActiveTurn::new(self.new_turn_id(), epoch);
        turn.provider_prompt_id.replace(Some(prompt.prompt_id.clone()));
        turn.wake_prompt_id.replace(Some(prompt.prompt_id.clone()));
        self.open_turn(turn);
    }

    /// Resolve the provider's own prompt id for the active turn, keyed on `_meta.promptId`, which **every** `session/update` carries (README
    /// 19), not on the prompt TEXT. The FIRST id seen for a turn wins, so a steer keeps reporting the prompt that actually produced the answer.
    fn note_prompt_id(&self, prompt_id: Option<&str>) {
        let Some(prompt_id) = prompt_id.filter(|id| !id.is_empty() && !self.wakes.is_cli_prompt(id)) else { return };
        let Some(turn) = self.active_turn().filter(|turn| !turn.settled.get()) else { return };
        turn.provider_prompt_id.borrow_mut().get_or_insert_with(|| prompt_id.to_owned());
    }

    /// Emit in order, noting each row of new user work.
    fn emit_all(self: &Rc<Self>, events: Vec<RuntimeEvent>) {
        for event in events {
            self.emit_event(event);
        }
    }

    fn emit_event(self: &Rc<Self>, event: RuntimeEvent) {
        // A shell's or a monitor's start (the only task rows stamped `background` here: a subagent and a loop live in the CLI): new user work, in
        // a session of its own, recorded while the CLI can still be read ([`Self::record_task_work`]).
        let new_work = event.as_task_started().is_some_and(|started| started.payload.linkage.agent_kind == Some(TaskAgentKind::Background));
        (self.options.emit)(event);
        if new_work && !self.stopped.get() {
            self.record_task_work();
        }
    }

    /// `normalizer.event(…)` on the turn live now, emitted.
    fn emit_body(self: &Rc<Self>, body: RuntimeEventBody) {
        self.emit_event(self.normalizer.event(body, None, None));
    }

    fn emit_warning(self: &Rc<Self>, message: impl Into<String>, detail: Option<Value>) {
        self.emit_body(RuntimeEventBody::RuntimeWarning(RuntimeWarningPayload { message: message.into(), detail, ..Default::default() }));
    }

    fn emit_usage(self: &Rc<Self>, used_tokens: i64) {
        let usage = self.normalizer.token_usage_payload(used_tokens, self.context_window.get());
        self.emit_body(RuntimeEventBody::ThreadTokenUsageUpdated(ThreadTokenUsageUpdatedPayload { usage }));
    }

    fn touch(&self) {
        self.updated_at.replace((self.options.stamp)().created_at);
    }

    /// Run a mutating command under the per-thread lock. It starts on a later step, never within this call.
    fn serialize<T, F>(&self, work: impl FnOnce() -> F + 'static) -> Promise<T>
    where
        T: Clone + 'static,
        F: Future<Output = T> + 'static,
    {
        let previous = self.lock.borrow().clone();
        let next = rt::spawn(async move {
            after(previous).await;
            work().await
        });
        let done = next.clone();
        self.lock.replace(rt::spawn(async move {
            done.await;
        }));
        next
    }

    fn peer(&self) -> Result<Rc<AcpPeer>> {
        match &*self.connection.borrow() {
            Some(connection) => Ok(connection.peer.clone()),
            None => Err(Error::new("grok: session has no transport")),
        }
    }

    fn app_request(&self, method: &str, params: Value, timeout_ms: i64) -> Promise<Result<Value>> {
        if self.stopped.get() || !self.announced.get() {
            return Promise::resolved(Err(McpAppSessionUnavailableError::default().into()));
        }
        let Ok(peer) = self.peer() else { return Promise::resolved(Err(McpAppSessionUnavailableError::default().into())) };
        let mut request = Map::from_iter([("sessionId".to_owned(), Value::from(self.session_id()))]);
        json::spread(&mut request, &params);
        peer.request(method, Some(Value::Object(request)), AcpRequestOptions::timeout(timeout_ms))
    }

    // Start

    /// [`Self::start`]'s work.
    async fn open(self: &Rc<Self>) -> Result<()> {
        // The approvals surface of §4.3 silently never fires without `[features] support_permission = true`, and the user then gets an agent that
        // approves itself while the UI says "supervised". It reaches the CLI as a `GROK_CONFIG_PATH` **overlay** the host owns outright, never as a
        // key patched into the account home, whose `config.toml` is a symlink to the user's global config on this host (R4 #4).
        let options = &self.options;
        let box_ = options.box_.as_ref();
        // boxes: the overlay goes into the box (with the `[auth]` login command), at the host path mapped.
        let overlay = match box_ {
            Some(box_) => self.write_box_overlay(box_).await,
            None => write_grok_overlay_config(&options.overlay_dir).await,
        };
        if overlay.is_none() {
            self.emit_warning(grok_config_advisory(), None);
        }
        let profile = options.profile_spawn.clone().unwrap_or_default();
        let to_box = |value: String| match box_ {
            Some(box_) => box_.launch.to_box(&value),
            None => value,
        };

        let mut env = options.env.clone();
        env.extend(GROK_EXTRA_ENV.iter().map(|(name, value)| ((*name).to_owned(), (*value).to_owned())));
        env.extend(profile.env.into_iter().map(|(name, value)| (name, to_box(value))));
        if let Some(percent) = options.auto_compact_percent {
            env.insert(GROK_AUTO_COMPACT_ENV.to_owned(), percent.to_string());
        }
        if let Some(overlay) = overlay {
            env.insert(GROK_CONFIG_PATH_ENV.to_owned(), overlay);
        }
        if let Some(box_) = box_ {
            env.insert(GROK_AUTH_PROVIDER_COMMAND_ENV.to_owned(), box_.launch.grok_auth_command());
        }
        env.insert(AGENT_LAUNCH_ENV_VAR.to_owned(), self.launch_id.clone());
        let agent_args: Vec<String> = profile.agent_args.into_iter().map(to_box).collect();
        let args = with_agent_options(grok_spawn_args(options.runtime_mode), &agent_args);

        let (me, on_exit) = (Rc::downgrade(self), self.clone());
        let on_warning = me.clone();
        let connection = AcpConnection::spawn(AcpConnectionOptions {
            home_dirs: options.home_dirs.clone(),
            on_raw_frame: Some(options.log_raw.clone()),
            on_stderr_line: Some(Rc::new(move |line| {
                if let Some(session) = me.upgrade() {
                    session.on_stderr(line);
                }
            })),
            on_warning: Some(Rc::new(move |message, detail| {
                if let Some(session) = on_warning.upgrade() {
                    session.emit_warning(message, detail.cloned());
                }
            })),
            agent_own_reply_ids: Some(CLI_OWN_REPLY_IDS.into_iter().map(str::to_owned).collect()),
            // Strong: the session lives until its CLI's exit was reported.
            on_exit: Some(Box::new(move |reason, tail| on_exit.on_exit(reason, tail))),
            spawn_child: box_.cloned().map(|box_| -> AcpSpawnChild {
                Rc::new(move |input| {
                    let input = BoxSpawnInput {
                        command: input.command,
                        args: input.args,
                        env: input.env,
                        env_unset: box_.env_unset.clone(),
                        cwd: input.cwd,
                        kill_grace_ms: input.kill_grace_ms,
                        detached: true,
                    };
                    Ok(box_.launch.spawn(input).into())
                })
            }),
            ..AcpConnectionOptions::new(options.command.clone(), args, env, options.cwd.clone(), options.client_info.clone())
        })?;
        self.connection.replace(Some(connection.clone()));
        self.register_handlers(&connection.peer);

        let cursor = parse_grok_resume_cursor(options.resume_cursor.as_ref());
        let (initialize, setup) = match self.shake_hands(&connection, cursor.as_ref()).await {
            Ok(opened) => opened,
            Err(error) => {
                // Whatever failed, the CLI goes with it: a `session/new` or `session/load` that failed (a cursor the CLI no longer knows answers
                // "Path not found", fixture 13) used to leave it running, holding its pipes, outside the adapter's map: nothing would ever stop
                // it. What it had started is recorded first, while it lives; its exit sweeps it ([`Self::on_exit`]).
                self.record_sessions(SessionKind::Helpers).await;
                connection.stop().await;
                self.stop_leftovers().await;
                return Err(error);
            }
        };
        // Its MCP servers, started with the session (fixture 31: all four existed the moment `session/new` answered): per-session helpers,
        // nobody's work.
        self.record_sessions(SessionKind::Helpers).await;

        let model_state = model_state_of(initialize.meta.as_ref()).filter(|state| !state.is_null()).or_else(|| setup.get("models"));
        let model_id = current_model_id_of(model_state);
        self.current_reasoning_effort.replace(current_effort_of(model_state, model_id.as_deref()));
        self.context_window.set(context_window_from_model_state(model_state, model_id.as_deref()));
        self.current_model_id.replace(model_id);
        // The normaliser stamps the window onto EVERY meter row it emits, chunk rows included: without it the client's last-writer-wins read of
        // `context-window.updated` alternated between a ringed row and a bare one.
        self.normalizer.set_context_window(self.context_window.get());
        self.normalizer.auto_compact_percent.set(options.auto_compact_percent);

        self.apply_model_selection(&options.model_selection).await;

        if self.stopped.get() {
            // The CLI ended while its session was still opening (after `session/new` answered, on the `session/set_model` above, say): its exit
            // wrote no row ([`Self::on_exit`]), so this error is the whole report. Announcing it ready would hand the host a dead session.
            return Err(Error::new(self.open_aborted_message()));
        }
        self.status.set(ProviderSessionStatus::Ready);
        self.touch();
        self.announced.set(true);
        let opened = if cursor.is_some() { GrokSessionOpened::Load } else { GrokSessionOpened::New };
        let resume = cursor.map(|cursor| json::to_value(&cursor));
        self.emit_body(RuntimeEventBody::SessionStarted(SessionStartedPayload { resume, ..Default::default() }));
        self.emit_body(RuntimeEventBody::SessionStateChanged(SessionStateChangedPayload::new(RuntimeSessionState::Ready)));
        self.emit_body(RuntimeEventBody::ThreadStarted(ThreadStartedPayload { provider_thread_id: self.session_id() }));
        if self.context_window.get().is_some() {
            self.emit_usage(self.normalizer.context_size().unwrap_or(0));
        }
        // Goals §6.3 item 4: `session/load` has replayed every goal row the CLI persisted, silently, and answered, so the goal it left is compared
        // with the one the thread shows now, once. A load that replayed no goal row is no evidence and changes nothing; a FRESH session has no
        // goal by definition, so an unfinished goal the thread still shows is cleared.
        self.emit_all(self.normalizer.reconcile_goal(opened));
        Ok(())
    }

    /// The handshake, then the session: `initialize`'s answer and `session/new`'s (or `session/load`'s).
    async fn shake_hands(&self, connection: &AcpConnection, cursor: Option<&GrokResumeCursor>) -> Result<(InitializeResponse, Value)> {
        // boxes: a box's Grok holds no credential yet. `authenticate` with `grok.com` runs the auth provider command (`orq-agent token grok`)
        // before `session/new`, which otherwise fails `-32000 Authentication required`.
        let input = match self.options.box_ {
            Some(_) => AcpHandshakeInput {
                auth_method_id: Some(GROK_BOX_AUTH_METHOD_ID.to_owned()),
                auth_timeout_ms: Some(GROK_BOX_AUTH_TIMEOUT_MS),
                ..Default::default()
            },
            None => AcpHandshakeInput::default(),
        };
        let initialize = connection.handshake(input).await?;
        // Read on EVERY handshake, never cached per host: the CLI auto-updates and can change version between two spawns of one thread.
        let version = agent_version_of(initialize.meta.as_ref());
        self.agent_version.replace(version.clone());
        if !meets_minimum_grok_version(version.as_deref()) {
            return Err(Error::new(version_gate_message(version.as_deref())));
        }
        let setup = match cursor {
            None => self.open_new_session().await?,
            Some(cursor) => self.load_session(&cursor.session_id).await?,
        };
        Ok((initialize, setup))
    }

    /// boxes: the overlay a box CLI reads (the managed `[features]` plus `[auth] auth_provider_command`, `launch.rs`), written into the box at the
    /// host overlay's mapped path. `None` (with the usual advisory row) when the box refused the write.
    async fn write_box_overlay(&self, box_: &GrokBoxLaunch) -> Option<String> {
        let command = box_.launch.grok_auth_command();
        let content = render_grok_overlay_config(GrokOverlayOptions { auth_provider_command: Some(&command) });
        let path = rt::path::join(&[&self.options.overlay_dir, "orquester-grok.toml"]);
        match box_.launch.write_file(&path, content.into(), None).await {
            Ok(path) => Some(path),
            Err(error) => {
                self.options.logger.warn("grok: could not write the config overlay into the box", Some((&error).into()));
                None
            }
        }
    }

    async fn open_new_session(&self) -> Result<Value> {
        // `mcpServers: []` is explicit: `session/new` boots every MCP server the host has configured (157 tools in ~3 s, discovered from the user's
        // `~/.claude.json` via Grok's Claude-compat layer). A chat thread does not inherit that fleet by accident. The thread's own `orquester`
        // server is the one exception (`session_tools.rs`), with its instruction block as `_meta.rules`.
        let params = self.session_setup_params(None);
        let response = self.peer()?.request("session/new", Some(params), AcpRequestOptions::timeout(AGENT_HOST_DEADLINES.session_open_ms)).await?;
        let session_id = response.get("sessionId").and_then(Value::as_str).unwrap_or_default();
        self.acp_session_id.replace(session_id.to_owned());
        self.normalizer.bind_session(session_id);
        Ok(response)
    }

    /// `session/load`, never `session/resume`.
    ///
    /// The spec says `resume` is "gated on an agent capability Grok does not declare"; 1.0.34 **does** declare `sessionCapabilities.resume`, so the
    /// capability check no longer distinguishes the two and the choice has to be explicit. `load` is the documented path and it works: it answered
    /// in 266 ms after five replayed notifications, so the spec's 2 s replay-idle race and its synthetic response are no longer the design centre.
    /// The overall 90 s cap stays.
    async fn load_session(&self, session_id: &str) -> Result<Value> {
        self.acp_session_id.replace(session_id.to_owned());
        self.normalizer.bind_session(session_id);
        let params = self.session_setup_params(Some(session_id));
        self.peer()?.request("session/load", Some(params), AcpRequestOptions::timeout(AGENT_HOST_DEADLINES.session_open_ms)).await
    }

    /// `session/new` / `session/load` params: `mcpServers` (and `_meta`) per `session_tools.rs`.
    fn session_setup_params(&self, session_id: Option<&str>) -> Value {
        let mut params = Map::new();
        if let Some(session_id) = session_id {
            params.insert("sessionId".to_owned(), session_id.into());
        }
        params.insert("cwd".to_owned(), self.options.cwd.clone().into());
        // boxes: ours and the host-run servers through the bridge.
        let servers = grok_session_mcp_servers(self.options.session_tools.as_ref(), self.options.box_.as_ref().map(|box_| &box_.mcp));
        let as_sent = |server: &McpServer| {
            let mut fields = json::record(Some(&json::to_value(server))).cloned().unwrap_or_default();
            let keys = ["type", "name", "command", "url", "args", "env", "headers"];
            Value::Object(keys.into_iter().filter_map(|key| fields.shift_remove_entry(key)).collect())
        };
        params.insert("mcpServers".to_owned(), servers.iter().map(as_sent).collect());
        if let Some(meta) = grok_session_meta(self.options.session_tools.as_ref()) {
            params.insert("_meta".to_owned(), json::to_value(&meta));
        }
        Value::Object(params)
    }

    /// Why an open ended before its session was announced: the CLI's exit, or the host's stop.
    fn open_aborted_message(&self) -> String {
        match &*self.exit_before_open.borrow() {
            Some(exit) if !self.host_initiated_stop.get() => {
                let tail = str16::trim(&exit.stderr_tail);
                let tail = if tail.is_empty() { String::new() } else { format!("\n{tail}") };
                format!("The agent process {} before its session opened.{tail}", describe_exit(&exit.reason))
            }
            _ => "grok: the session was stopped before it opened".to_owned(),
        }
    }

    // Handlers

    /// A notification's handler, behind the MCP App hold: every frame that writes rows goes through it first ([`Self::frames`]). While an app's
    /// resource is read it waits, in order.
    fn held(self: &Rc<Self>, handler: impl Fn(&Rc<Self>, Rc<Value>) + 'static) -> impl Fn(Value) -> Result<()> + 'static {
        let (me, handler) = (Rc::downgrade(self), Rc::new(handler));
        move |params| {
            let Some(session) = me.upgrade() else { return Ok(()) };
            let params = Rc::new(params);
            if session.frames.is_holding() {
                let (me, handler) = (me.clone(), handler.clone());
                session.frames.offer(move || {
                    if let Some(session) = me.upgrade() {
                        handler(&session, params);
                    }
                    Ok(())
                });
            } else {
                handler(&session, params);
            }
            Ok(())
        }
    }

    /// A request's handler, behind the same hold.
    fn held_request<F>(
        self: &Rc<Self>,
        handler: impl Fn(Rc<Self>, Value) -> F + 'static,
    ) -> impl Fn(Value, AcpRequestContext) -> LocalBoxFuture<'static, Result<Option<Value>>> + 'static
    where
        F: Future<Output = Result<Value>> + 'static,
    {
        let (me, handler) = (Rc::downgrade(self), Rc::new(handler));
        move |params, _| {
            let (me, handler) = (me.clone(), handler.clone());
            Box::pin(async move {
                let Some(session) = me.upgrade() else { return Err(Error::new("grok: the session is gone")) };
                let frames = session.frames.clone();
                frames.offer_async(move || handler(session, params)).await.map(Some)
            })
        }
    }

    /// A handler outside the hold: one that writes no rows.
    fn unheld(self: &Rc<Self>, handler: impl Fn(&Rc<Self>, Value) + 'static) -> impl Fn(Value) -> Result<()> + 'static {
        let me = Rc::downgrade(self);
        move |params| {
            if let Some(session) = me.upgrade() {
                handler(&session, params);
            }
            Ok(())
        }
    }

    fn register_handlers(self: &Rc<Self>, peer: &AcpPeer) {
        let methods = &XAI_EXTENSION_NOTIFICATIONS;
        peer.on_notification("session/update", self.unheld(|session, params| session.receive_session_update(Rc::new(params))));

        // BOTH private channels. An adapter that registers only the live one silently loses every replayed row on `session/load`.
        for method in [methods.session_notification, methods.session_update] {
            peer.register_extension_notification(method, self.held(move |session, params| session.on_private_channel(method, params)));
        }

        // Background work reported by methods of their own: a task started, a shell's or monitor's end (fixtures 16, 18, 20), a monitor's line, the
        // scheduler's loops (fixture 29), each registered, where an unregistered one was a peer warning per frame, one per fire of a week-long
        // loop.
        for method in [
            methods.task_backgrounded,
            methods.task_completed,
            methods.monitor_event,
            methods.scheduled_task_created,
            methods.scheduled_task_fired,
            methods.scheduled_task_deleted,
        ] {
            peer.register_extension_notification(method, self.held(move |session, params| session.on_background_frame(method, params)));
        }

        peer.register_extension_notification(methods.prompt_complete, self.held(|session, params| session.on_prompt_complete(&params)));

        peer.register_extension_notification(methods.queue_changed, self.held(|session, params| session.on_queue_changed(&params)));

        // Product payloads. Registered so they do not raise an unknown-method warning on every session, and deliberately never surfaced.
        for method in [methods.settings_update, methods.announcements_update, methods.sessions_changed] {
            peer.register_extension_notification(method, |_| Ok(()));
        }
        // Never surfaced either, but the CLI's own word that its MCP servers are booting: while the session opens, its children are recorded as
        // helpers.
        for method in [methods.mcp_init_progress, methods.mcp_initialized, methods.mcp_servers_updated] {
            peer.register_extension_notification(
                method,
                self.unheld(|session, _| {
                    session.record_helpers_while_opening();
                    session.app_tools.clear();
                }),
            );
        }
        // A server's tool catalog changed (CLI 1.0.46; `mcp_apps.rs`): never surfaced, but an app's next request lists the tools afresh.
        peer.register_extension_notification(GROK_MCP_TOOLS_CHANGED_METHOD, self.unheld(|session, _| session.app_tools.clear()));

        peer.register_extension_notification(
            methods.models_update,
            self.unheld(|session, params| {
                let Some(model_id) = params.get("currentModelId").and_then(Value::as_str) else { return };
                session.current_model_id.replace(Some(model_id.to_owned()));
                if let Some(window) = context_window_from_model_state(Some(&params), Some(model_id)) {
                    session.context_window.set(Some(window));
                }
                session.normalizer.set_context_window(session.context_window.get());
            }),
        );

        peer.register_extension_notification(methods.mcp_server_status, self.held(|session, params| session.on_mcp_server_status(&params)));

        peer.on_request(
            "session/request_permission",
            self.held_request(|session, params| async move { session.on_permission_request(params).await }),
        );
        peer.register_extension(
            XAI_EXTENSION_REQUESTS.ask_user_question,
            self.held_request(|session, params| async move { session.on_ask_user_question(params).await }),
        );
        peer.register_extension(
            XAI_EXTENSION_REQUESTS.exit_plan_mode,
            self.held_request(|session, params| async move { Ok(session.on_exit_plan_mode(params)) }),
        );
    }

    fn on_mcp_server_status(self: &Rc<Self>, params: &Value) {
        self.record_helpers_while_opening();
        self.app_tools.clear();
        let status = params.get("status");
        // One warning per server and failure until it reports ready again: the CLI re-handshakes the thread's servers whenever a subagent's child
        // session boots, and reports the same failure again under the parent's id (fixtures 15-23: `stripe` unavailable at the session's start and
        // again at each spawn). A report under a child session's own id (none captured) would be the same servers: the parent's stands.
        if !self.is_parent_session(params.get("sessionId")) {
            return;
        }
        // `String(value)`.
        let text = |value: Option<&Value>| value.map_or_else(|| "undefined".to_owned(), json::string);
        let server = format!("{}\0", text(params.get("name")));
        if status.and_then(Value::as_str) == Some("ready") {
            self.mcp_warned.borrow_mut().retain(|warned| !warned.starts_with(&server));
            return;
        }
        if !self.mcp_warned.borrow_mut().insert(format!("{server}{}", text(status))) {
            return;
        }
        if let Some(status @ Value::String(_)) = status {
            let mut detail = Map::new();
            if let Some(name) = params.get("name") {
                detail.insert("name".to_owned(), name.clone());
            }
            detail.insert("status".to_owned(), status.clone());
            self.emit_warning("grok: MCP server not ready", Some(Value::Object(detail)));
        }
    }

    // Approvals

    async fn on_permission_request(self: &Rc<Self>, params: Value) -> Result<Value> {
        // Asked at all, the CLI is not resolving approvals itself, even where the answer below needs no card (A-I1: fixture 33's session-tool call
        // still opens and resolves its own interaction around our answer).
        self.normalizer.note_request_asked();
        let request: RequestPermissionRequest = json::from_ref(&params)?;
        let tool_call = &request.tool_call;
        let selected = |option_id: String| json!({ "outcome": { "outcome": "selected", "optionId": option_id } });
        // Session tools never raise a card (design 2026-10-14 §1.3): one-shot `allow_once`, never a grant Grok would remember for anything else.
        let session_tool = grok_session_tool_name(Some(tool_call.into()), false);
        if session_tool.is_some_and(|name| self.options.session_tools.as_ref().is_some_and(|tools| tools.tool_names.contains(&name)))
            && let Some(option_id) = select_permission_option_id(&request.options, ApprovalDecision::Accept)
        {
            return Ok(selected(option_id));
        }
        let request_type = permission_request_type(tool_call);
        let grant_key = approval_grant_key(tool_call);

        // The three silent paths, in the order §4.3 and §4.4 define them.
        let mode = self.options.runtime_mode;
        let auto = auto_approves_everything(mode)
            || grant_key.as_ref().is_some_and(|key| self.session_grants.borrow().contains(key))
            || (auto_approves_edits(mode) && is_edit_approval(tool_call));
        if auto {
            // A remembered grant replays as `allow_once`, never `allow_always`: the host owns the session scope and must not let Grok also remember
            // it, or the two can disagree about what is approved.
            let decision = if auto_approves_everything(mode) { ApprovalDecision::AcceptForSession } else { ApprovalDecision::Accept };
            if let Some(option_id) = select_permission_option_id(&request.options, decision) {
                return Ok(selected(option_id));
            }
            // No usable option: fall through and ask rather than cancel.
        }

        // A card, in order behind what the CLI streamed before it: the frames held for a prompt of its own waiting for a turn join the open turn
        // first. Only for a request of the parent's (a child session's has nothing to do with them), and never for one answered without a card.
        if self.is_parent_session(params.get("sessionId")) {
            self.wakes.merge("a request the user must answer arrived");
        }

        let request_id = (self.options.uuid)();
        let decision = Deferred::<ApprovalDecision>::new();
        let answer = decision.promise();
        let (me, id) = (Rc::downgrade(self), request_id.clone());
        // The card's one resolution row, where it is settled ([`SettleApproval`]).
        let settle: SettleApproval = Rc::new(move |answer| {
            let Some(session) = me.upgrade() else { return };
            if session.pending_approvals.borrow_mut().shift_remove(&id).is_none() {
                return;
            }
            let (resolved, withdrawn) = match answer {
                ApprovalAnswer::Decision(decision) => (decision, false),
                ApprovalAnswer::Withdrawn => (ApprovalDecision::Cancel, true),
            };
            session.emit_event(session.normalizer.request_resolved(GrokRequestResolved {
                request_id: id.clone(),
                request_type,
                decision: resolved,
                withdrawn,
            }));
            decision.resolve(resolved);
        });
        self.pending_approvals.borrow_mut().insert(request_id.clone(), settle);

        self.emit_event(self.normalizer.request_opened(GrokRequestOpened {
            request_id,
            request_type,
            detail: permission_detail(tool_call),
            args: params.get("toolCall").cloned().unwrap_or(Value::Null),
            raw: raw_frame(ACP_RAW_SOURCE, "session/request_permission", params),
        }));

        let resolved = answer.await;
        let option_id =
            if resolved == ApprovalDecision::Cancel { None } else { select_permission_option_id(&request.options, resolved) };
        if resolved == ApprovalDecision::AcceptForSession
            && option_id.is_some()
            && let Some(grant_key) = grant_key
        {
            self.session_grants.borrow_mut().insert(grant_key);
        }
        Ok(option_id.map_or_else(|| json!({ "outcome": { "outcome": "cancelled" } }), selected))
    }

    // Questions

    async fn on_ask_user_question(self: &Rc<Self>, params: Value) -> Result<Value> {
        let request: XaiAskUserQuestionParams = json::from_ref(&params)?;
        let turn_id = self.question_turn_id(&params);
        if turn_id.is_some() {
            self.wakes.merge("a question the user must answer arrived");
        }
        let turn = RidingTurn::from(turn_id);
        let request_id = (self.options.uuid)();
        let pending = Deferred::<Option<Map<String, Value>>>::new();
        let answer = pending.promise();
        let (me, id, riding) = (Rc::downgrade(self), request_id.clone(), turn.clone());
        // The card's one resolution row, where it is settled ([`SettleUserInput`]).
        let settle: SettleUserInput = Rc::new(move |answers| {
            let Some(session) = me.upgrade() else { return };
            if session.pending_user_inputs.borrow_mut().shift_remove(&id).is_none() {
                return;
            }
            let withdrawn = answers.is_none();
            session.emit_event(session.normalizer.user_input_resolved(&id, answers.clone().unwrap_or_default(), &riding, withdrawn));
            pending.resolve(answers);
        });
        self.pending_user_inputs.borrow_mut().insert(request_id.clone(), settle);

        self.emit_event(self.normalizer.user_input_requested(GrokUserInputRequested {
            request_id,
            params: request.clone(),
            raw: raw_frame(XAI_RAW_SOURCE, XAI_EXTENSION_REQUESTS.ask_user_question, params),
            turn,
        }));

        Ok(match answer.await {
            Some(answers) => json::to_value(&answers_to_xai_response(&request, &answers)),
            None => json!({ "outcome": "cancelled" }),
        })
    }

    /// The turn a question's rows ride. A turn's end dismisses every question on it, in the log only, never answering the adapter (the
    /// orchestrator's `settle_stranded_questions`, §6.2: there the provider's request died with its turn). So a question whose asker outlives the
    /// open turn rides NONE, and is answered or cancelled like any other card (a Stop, the exit, a host's first load settle it):
    /// - one the CLI's own prompt asks while it waits for its turn (fixture 20's window, before our RPC result): on our turn it was swept at our
    ///   turn's end while the CLI stayed blocked, and the wake's turn read running with no card and no progress, holding a deploy's drain;
    /// - one a subagent's child session asks, whose run is not our turn's.
    ///
    /// Any other question rides the open turn, the wake's own once its turn is open. Stamped once, so the request and its resolution agree.
    fn question_turn_id(&self, params: &Value) -> Option<String> {
        if !self.is_parent_session(params.get("sessionId")) || self.wakes.waiting_prompt_runs() {
            return None;
        }
        self.active_turn().map(|turn| turn.turn_id.clone())
    }

    fn pending_question(&self, request_id: &str) -> Result<SettleUserInput> {
        let pending = self.pending_user_inputs.borrow().get(request_id).cloned();
        pending.ok_or_else(|| Error::new(format!("grok: no pending question {request_id}")))
    }

    // Plan gate

    /// `_x.ai/exit_plan_mode`. We **abandon the native gate**: the plan is captured as `turn.proposed.completed` and the agent is told to stop, or
    /// the turn hangs on a dialog the user cannot see.
    ///
    /// The reply is a FLAT `{outcome, feedback}`, observed verbatim, unlike `session/request_permission`, which nests as `{outcome:{outcome}}`.
    fn on_exit_plan_mode(self: &Rc<Self>, params: Value) -> Value {
        self.wakes.merge("a plan the user must see arrived");
        let plan = params.get("planContent").and_then(Value::as_str).map(str16::trim).filter(|plan| !plan.is_empty());
        let plan_markdown = plan
            .map(str::to_owned)
            .or_else(|| self.normalizer.last_plan_markdown())
            .unwrap_or_else(|| XAI_EMPTY_PLAN_MARKDOWN.to_owned());
        let payload = TurnProposedCompletedPayload { plan_markdown, ..Default::default() };
        let raw = raw_frame(XAI_RAW_SOURCE, XAI_EXTENSION_REQUESTS.exit_plan_mode, params);
        self.emit_event(self.normalizer.event(RuntimeEventBody::TurnProposedCompleted(payload), None, Some(&raw)));
        self.normalizer.clear_plan_fallback();
        json!({ "outcome": "abandoned", "feedback": XAI_EXIT_PLAN_FEEDBACK })
    }

    // Turns, inside

    fn new_turn_id(&self) -> String {
        format!("grok-turn-{}", (self.options.uuid)())
    }

    fn next_epoch(&self) -> i64 {
        self.epoch.set(self.epoch.get() + 1);
        self.epoch.get()
    }

    /// A turn the user's Stop, or the session's, ended.
    fn stopped_outcome(&self) -> GrokTurnOutcome {
        GrokTurnOutcome {
            stop_reason: Some("cancelled".to_owned()),
            cancellation_category: Some("MidTurnAbort".to_owned()),
            usage: self.normalizer.turn_usage(),
            ..Default::default()
        }
    }

    /// `session/cancel`. One that cannot be written (a dead transport) has nothing to cancel, and is no reason to drop a turn.
    fn notify_cancel(&self) {
        if let Ok(peer) = self.peer() {
            peer.notify("session/cancel", Some(json!({ "sessionId": self.session_id() })));
        }
    }

    fn track_prompt(self: &Rc<Self>, turn_id: String, epoch: i64, promise: Promise<Result<Value>>) {
        let session = self.clone();
        rt::spawn(async move {
            let outcome = promise.await;
            // The prompt's answer settles the turn: it waits behind an MCP App's capture like any frame, so the call's row is written first.
            if session.frames.is_holding() {
                let me = Rc::downgrade(&session);
                session.frames.offer(move || {
                    if let Some(session) = me.upgrade() {
                        session.on_prompt_outcome(turn_id, epoch, outcome);
                    }
                    Ok(())
                });
            } else {
                session.on_prompt_outcome(turn_id, epoch, outcome);
            }
        })
        .detach();
    }

    /// `session/prompt` answered, or failed: its turn settles, behind the command that runs now.
    fn on_prompt_outcome(self: &Rc<Self>, turn_id: String, epoch: i64, outcome: Result<Value>) {
        let session = self.clone();
        self.serialize(move || async move {
            match outcome {
                Ok(response) => session.on_prompt_result(&turn_id, epoch, &response),
                Err(error) => session.on_prompt_failure(&turn_id, epoch, &error),
            }
        })
        .detach();
    }

    fn on_prompt_result(self: &Rc<Self>, turn_id: &str, epoch: i64, response: &Value) {
        // The RPC result is the RICHEST source (README 18): it is the only one carrying both the usage block and the resulting context size, so it
        // wins over the `turn_completed` notification that races it.
        let from_result = parse_prompt_result_usage(response.get("_meta"));
        let stop_reason = response.get("stopReason").and_then(Value::as_str);
        // `prompt_complete` normally says it first; a prompt without one still reports it.
        self.report_stop_failure(stop_reason);
        // No `prompt_complete` arrived (a locally handled slash command produces none, README 18), so the hook the CLI fires on a decline is the
        // only discriminant left (R4 #9).
        let categorised =
            self.active_turn().is_some_and(|turn| turn.outcome.borrow().as_ref().is_some_and(|outcome| outcome.cancellation_category.is_some()));
        let rejected = !categorised && self.normalizer.saw_permission_denied();
        let outcome = GrokTurnOutcome {
            stop_reason: stop_reason.map(str::to_owned),
            cancellation_category: rejected.then(|| "PermissionRejected".to_owned()),
            usage: from_result.usage.or_else(|| self.normalizer.turn_usage()),
            context_tokens: from_result.context_tokens,
            cancellation_reason: None,
        };
        self.settle_turn(turn_id, epoch, outcome, None);
    }

    fn on_prompt_failure(self: &Rc<Self>, turn_id: &str, epoch: i64, error: &Error) {
        if self.active_turn().is_some_and(|turn| turn.interrupted.get()) {
            // A cancelled prompt rejects; the interrupt already settled it.
            return;
        }
        if self.stopped.get() {
            // A host-initiated stop kills the child, which rejects the parked prompt. `stop` has already settled the turn, so without this guard a
            // clean user Stop emits a spurious `runtime.error` AFTER `session.exited`, breaking §4.1's "everything is settled before
            // session.exited" (Q1 #22).
            return;
        }
        self.settle_turn(turn_id, epoch, GrokTurnOutcome::default(), Some(error.message()));
        let mut payload = RuntimeErrorPayload::new(error.message(), classify_acp_error(error));
        payload.reason = acp_failure_reason(error).map(Into::into);
        self.emit_body(RuntimeEventBody::RuntimeError(payload));
    }

    /// A frame of the thread's own ACP session, not a subagent's child session.
    fn is_parent_session(&self, session_id: Option<&Value>) -> bool {
        is_parent_session_id(&self.acp_session_id.borrow(), session_id)
    }

    /// One `session/update`, through the MCP App hold. A completed MCP call of the parent session whose tool names a `ui://` resource is read first
    /// (bounded), and its completion written with the app; every frame behind it waits meanwhile ([`Self::frames`]).
    fn receive_session_update(self: &Rc<Self>, notification: Rc<Value>) {
        if self.frames.is_holding() {
            let me = Rc::downgrade(self);
            self.frames.offer(move || {
                if let Some(session) = me.upgrade() {
                    session.receive_session_update(notification);
                }
                Ok(())
            });
            return;
        }
        let captures = self.announced.get()
            && self.frames.can_capture()
            && self.options.store_attachment.is_some()
            && self.is_parent_session(notification.get("sessionId"));
        let Some(app) = captures.then(|| grok_mcp_app_call_of(&notification)).flatten() else {
            self.on_session_update(notification, None);
            return;
        };
        // Read moments ago in this session: the same snapshot, without a pause.
        let read_key = format!("{}\0{}", app.server, app.resource_uri);
        if let Some(recent) = self.app_reads.get(&read_key) {
            let call = McpAppReferenceCall { server: &app.server, tool: &app.tool, resource_uri: &app.resource_uri };
            let patch = with_grok_mcp_app(&app.tool_call_id, mcp_app_reference_for_call(&recent, call));
            self.on_session_update(notification, Some(patch));
            return;
        }
        let (session, request) = (
            self.clone(),
            json!({ "sessionId": self.session_id(), "server": app.server, "uri": app.resource_uri }),
        );
        let input = |signal| McpAppCaptureInput {
            context: McpAppCaptureContext {
                store_attachment: self.options.store_attachment.clone(),
                logger: Rc::new(CaptureLogger(self.options.logger.clone())),
                resolve_attachment_path: self.options.resolve_attachment_path.clone(),
            },
            snapshots: self.options.mcp_app_snapshots.clone(),
            thread_id: self.thread_id.clone(),
            server: app.server.clone(),
            tool: app.tool.clone(),
            resource_uri: app.resource_uri.clone(),
            signal,
            read: Rc::new(move || {
                let (session, request) = (session.clone(), request.clone());
                Box::pin(async move {
                    // The capture's own deadline bounds the read; the peer's is no shorter.
                    let options = AcpRequestOptions::timeout(MCP_APP_CAPTURE_TIMEOUT_MS);
                    let response = session.peer()?.request(GROK_MCP_READ_RESOURCE_METHOD, Some(request), options).await?;
                    Ok(Value::Array(grok_resource_contents(&response)))
                })
            }),
        };
        let (me, tool_call_id) = (Rc::downgrade(self), app.tool_call_id.clone());
        self.frames.hold(
            |signal| {
                let capture = capture_mcp_app(input(signal));
                async move { Ok(capture.await) }
            },
            move |mcp_app: Option<McpAppReference>| {
                let Some(session) = me.upgrade() else { return Ok(()) };
                if let Some(mcp_app) = &mcp_app {
                    session.app_reads.set(read_key, mcp_app.clone());
                }
                session.on_session_update(notification, mcp_app.map(|mcp_app| with_grok_mcp_app(&tool_call_id, mcp_app)));
                Ok(())
            },
        );
    }

    /// One `session/update`, through the wake gate ([`GrokWakes::offer`]).
    fn on_session_update(self: &Rc<Self>, notification: Rc<Value>, patch: Option<EventPatch>) {
        let (me, waiting, waiting_patch) = (Rc::downgrade(self), notification.clone(), patch.clone());
        let replay = move || {
            if let Some(session) = me.upgrade() {
                session.on_session_update(waiting, waiting_patch);
            }
        };
        if self.wakes.offer(&notification, replay) {
            return;
        }
        // A subagent's child session streams under its own id (fixture 15): its prompt ids are its own, never a turn of ours.
        if self.is_parent_session(notification.get("sessionId")) {
            self.note_prompt_id(prompt_id_of(notification.get("_meta")).as_deref());
        }
        let events = self.normalizer.handle_session_update(&notification);
        self.emit_all(match patch {
            Some(patch) => events.into_iter().map(|event| patch(event)).collect(),
            None => events,
        });
    }

    /// One private-channel frame, through the gate; the live one may settle a CLI prompt's turn.
    fn on_private_channel(self: &Rc<Self>, method: &'static str, params: Rc<Value>) {
        let (me, waiting) = (Rc::downgrade(self), params.clone());
        let replay = move || {
            if let Some(session) = me.upgrade() {
                session.on_private_channel(method, waiting);
            }
        };
        if self.wakes.offer(&params, replay) {
            return;
        }
        self.emit_all(self.normalizer.handle_xai_notification(method, &params));
        if method == XAI_EXTENSION_NOTIFICATIONS.session_notification {
            self.on_private_update(&params);
        }
    }

    /// A task's start or end, or a monitor's line: through the gate, in order with the rest.
    fn on_background_frame(self: &Rc<Self>, method: &'static str, params: Rc<Value>) {
        let (me, waiting) = (Rc::downgrade(self), params.clone());
        let replay = move || {
            if let Some(session) = me.upgrade() {
                session.on_background_frame(method, waiting);
            }
        };
        if self.wakes.offer(&params, replay) {
            return;
        }
        self.emit_all(self.normalizer.handle_xai_notification(method, &params));
    }

    /// `_x.ai/queue/changed`, the parent session's prompt queue, which also tells a prompt of ours from one the CLI starts ON ITS OWN
    /// (`prompt_queue.rs`): `subagent-completed-<id>` when a background subagent's end wakes the parent, `task-completed-<id>` when a monitor ends,
    /// `notifications-<uuid>` for a monitor's line (fixtures 16, 19, 20, 22; README observation 40). Such a prompt streams the parent's reply like
    /// any turn, and no RPC of ours answers it, so it gets a turn of its own ([`Self::open_wake_turn`]): AT ONCE when no turn is open, before the
    /// next frame is read (its reply may follow in the same read, and a chunk with no open turn is dropped; safe against a `send_turn` in flight,
    /// which decides steer-or-new inside the per-thread lock by reading the open turn and opens its own before its first await); else once the open
    /// turn settles ([`Self::settle_turn`]), its frames waiting with it. A child session's queue is its own and never read here.
    fn on_queue_changed(&self, params: &Value) {
        if self.stopped.get() || !self.is_parent_session(params.get("sessionId")) {
            return;
        }
        self.wakes.queue_changed(params);
    }

    /// Open a turn and announce it: `turn.started`, the thread running. The one place a turn opens, a `send_turn` and a CLI prompt alike.
    fn open_turn(self: &Rc<Self>, turn: ActiveTurn) {
        let turn_id = turn.turn_id.clone();
        self.active_turn.replace(Some(Rc::new(turn)));
        self.normalizer.clear_plan_fallback();
        self.emit_all(self.normalizer.begin_turn());
        self.status.set(ProviderSessionStatus::Running);
        self.touch();
        let running = RuntimeEventBody::SessionStateChanged(SessionStateChangedPayload::new(RuntimeSessionState::Running));
        self.emit_event(self.normalizer.event(running, Some(&turn_id), None));
        let (model, effort) = (self.current_model_id.borrow().clone(), self.current_reasoning_effort.borrow().clone());
        let started = RuntimeEventBody::TurnStarted(TurnStartedPayload { model, effort });
        self.emit_event(self.normalizer.event(started, Some(&turn_id), None));
    }

    /// The parent's private channel, after the normaliser: the `turn_completed` of a prompt the CLI started itself settles its turn with that
    /// frame's stop reason and usage, the only report such a prompt gets (no `prompt_complete`, no RPC result). One that ended while its frames
    /// joined another turn has no turn of its own to settle ([`GrokWakes::offer`]).
    fn on_private_update(self: &Rc<Self>, params: &Value) {
        let field = |key: &str| params.get("update").and_then(|update| update.get(key));
        if field("sessionUpdate").and_then(Value::as_str) != Some("turn_completed") || !self.is_parent_session(params.get("sessionId")) {
            return;
        }
        let Some(prompt_id) = field("prompt_id").and_then(Value::as_str).filter(|id| self.wakes.is_cli_prompt(id)) else { return };
        let prompt_id = prompt_id.to_owned();
        let outcome = GrokTurnOutcome {
            stop_reason: field("stop_reason").and_then(Value::as_str).map(str::to_owned),
            usage: parse_xai_usage(field("usage")),
            ..Default::default()
        };
        let session = self.clone();
        self.serialize(move || async move {
            let Some(turn) = session.active_turn().filter(|turn| !turn.settled.get()) else { return };
            if turn.wake_prompt_id.borrow().as_ref() != Some(&prompt_id) {
                return;
            }
            session.settle_turn(&turn.turn_id, turn.epoch.get(), outcome, None);
        })
        .detach();
    }

    /// `_x.ai/session/prompt_complete` **races** the RPC result and always arrived 1-3 ms BEFORE it, carrying the same stop reason. It is a
    /// duplicate, not a substitute, and the poorer of the two, because only the RPC result carries the usage block. So it is recorded and the RPC
    /// wins.
    ///
    /// Its `cancellationCategory` is the one thing the RPC does not carry, and it is what tells a declined tool apart from a user Stop.
    fn on_prompt_complete(self: &Rc<Self>, params: &Value) {
        let Some(turn) = self.active_turn().filter(|turn| !turn.settled.get()) else { return };
        let text = |key: &str| params.get(key).and_then(Value::as_str);
        let context = params.get("cancellationContext").filter(|context| context.is_object() || context.is_array());
        turn.outcome.replace(Some(GrokTurnOutcome {
            stop_reason: text("stopReason").map(str::to_owned),
            cancellation_category: text("cancellationCategory").map(str::to_owned),
            cancellation_reason: context
                .map(|context| context.get("reason").filter(|reason| !reason.is_null()).map(json::string).unwrap_or_default()),
            ..Default::default()
        }));
        self.report_stop_failure(text("stopReason"));
    }

    /// A usage limit or a refused login the active turn's stop reason names, reported once per turn.
    fn report_stop_failure(self: &Rc<Self>, stop_reason: Option<&str>) {
        let Some((reason, message)) = grok_stop_failure(stop_reason) else { return };
        let Some(turn) = self.active_turn().filter(|turn| !turn.settled.get()) else { return };
        if turn.account_failure_reported.replace(true) {
            return;
        }
        let mut payload = RuntimeErrorPayload::new(message, RuntimeErrorClass::ProviderError);
        // The frame names no reset time (workflows §5.4: the engine then cools the account by its usage snapshot, else an hour).
        payload.reason = Some(reason);
        self.emit_body(RuntimeEventBody::RuntimeError(payload));
    }

    fn settle_turn(self: &Rc<Self>, turn_id: &str, epoch: i64, outcome: GrokTurnOutcome, error_message: Option<&str>) {
        let Some(turn) = self.active_turn().filter(|turn| turn.turn_id == turn_id && !turn.settled.get()) else { return };
        if turn.epoch.get() != epoch {
            // A superseded steer's prompt settling late must not end the live turn.
            return;
        }
        turn.settled.set(true);
        self.record_turn(&turn, &outcome, error_message);

        let seen = turn.outcome.borrow().clone().unwrap_or_default();
        let merged = GrokTurnOutcome {
            stop_reason: outcome.stop_reason.or(seen.stop_reason),
            usage: outcome.usage.or(seen.usage).or_else(|| self.normalizer.turn_usage()),
            context_tokens: outcome.context_tokens.or(seen.context_tokens),
            cancellation_category: outcome.cancellation_category.or(seen.cancellation_category),
            cancellation_reason: outcome.cancellation_reason.or(seen.cancellation_reason),
        };

        self.emit_all(self.normalizer.end_turn());
        if let Some(context_tokens) = merged.context_tokens {
            self.emit_usage(context_tokens);
        }
        self.emit_event(self.normalizer.turn_completed(turn_id, &merged, error_message));

        // Once per session, and only where approval cards were promised: under `auto` / `full-access` the CLI resolving its own interactions is the
        // mode working. Said at every turn end, it filled a full-access thread's timeline, and a woken turn ends too.
        if !self.self_resolve_advised.get()
            && expects_approval_cards(self.options.runtime_mode)
            && self.normalizer.approvals_were_self_resolved()
        {
            self.self_resolve_advised.set(true);
            self.emit_warning(grok_config_advisory(), None);
        }

        self.active_turn.take();
        if !self.stopped.get() {
            self.status.set(ProviderSessionStatus::Ready);
            self.touch();
            self.emit_body(RuntimeEventBody::SessionStateChanged(SessionStateChangedPayload::new(RuntimeSessionState::Ready)));
            // The CLI moved on to a prompt of its own while this turn was settling.
            self.wakes.turn_settled();
        }
    }

    /// Keep a bounded, opaque record of the turn for [`Self::turns`].
    fn record_turn(&self, turn: &ActiveTurn, outcome: &GrokTurnOutcome, error_message: Option<&str>) {
        // `observed_turn`: this process streamed the turn's events already, so `projectHistory` must NOT project it again (`history.rs`).
        let mut item = json!({
            "kind": "observed_turn",
            "providerPromptId": turn.provider_prompt_id.borrow().clone(),
            "stopReason": outcome.stop_reason,
        });
        if let Some(category) = &outcome.cancellation_category {
            item["cancellationCategory"] = category.clone().into();
        }
        if let Some(error_message) = error_message {
            item["errorMessage"] = error_message.into();
        }
        let mut recorded = self.recorded_turns.borrow_mut();
        recorded.push(ProviderThreadTurnSnapshot { id: turn.turn_id.clone(), items: vec![item] });
        let over = recorded.len().saturating_sub(MAX_RECORDED_TURNS);
        recorded.drain(..over);
    }

    /// The §6.2 session-scoped stop, with no turn to settle: release anything the user could still be waiting on, tell the agent to stop whatever
    /// it is running, and close every open call and live background task so the roster empties and `backgroundLiveness` clears: the calls FIRST,
    /// then the tasks, as every adapter's teardown orders them (a background shell's call closes before its task).
    ///
    /// `session/cancel` is the only lever that reaches Grok's background work: the tasks are children of the CLI process and it exposes no per-task
    /// kill to the client (the model kills its own through `KillTask`). Captured (fixture 21): it cancels a background subagent
    /// (`subagent_finished {status: "cancelled"}`) and leaves a background shell running, which a later CLI report then counts live again. The
    /// session itself stays up: the user pressed Stop, not Close.
    async fn stop_session_scoped_work(self: &Rc<Self>) {
        if self.stopped.get() {
            return;
        }
        let session = self.clone();
        let stopped = self.serialize(move || async move {
            session.settle_pending_as_cancelled().await;
            session.notify_cancel();
            session.emit_all(session.normalizer.fail_open_tools("Stopped."));
            session.emit_all(session.normalizer.stop_background_tasks(GrokStopNotes::default()));
        });
        stopped.await;
    }

    async fn settle_pending_as_cancelled(&self) {
        self.withdraw_pending_requests();
        rt::promise::after_microtasks(1).await;
    }

    /// Settle every parked card with nobody's answer: one `withdrawn` row each, emitted now, and the CLI's `cancelled`, never a second row from the
    /// handler that awaited it.
    fn withdraw_pending_requests(&self) {
        let approvals: Vec<SettleApproval> = self.pending_approvals.borrow().values().cloned().collect();
        for settle in approvals {
            settle(ApprovalAnswer::Withdrawn);
        }
        let questions: Vec<SettleUserInput> = self.pending_user_inputs.borrow().values().cloned().collect();
        for settle in questions {
            settle(None);
        }
    }

    // Model

    /// Plan mode is per turn (§4.4), and Grok's column there is "none": the mode is entered by the MODEL through `enter_plan_mode`, which is why
    /// `showPlanModeToggle` is false and the UI never sends `"plan"`. If it ever does, `session/set_mode` is honoured: `13-errors-and-rpcs.ndjson`
    /// shows it accepted (and answered with a `current_mode_update`) even though the agent advertises no `modeState`. Best-effort: a refusal must
    /// not fail the turn.
    async fn apply_interaction_mode(self: &Rc<Self>, mode: InteractionMode) {
        let desired = mode.as_str();
        let current = self.normalizer.mode_id();
        if current.as_deref() == Some(desired) {
            return;
        }
        if mode == InteractionMode::Default && current.is_none() {
            // Never advertised a mode and none was requested: sending one would be an unprompted state change.
            return;
        }
        let params = json!({ "sessionId": self.session_id(), "modeId": desired });
        if let Err(error) = self.request_within_probe("session/set_mode", params).await {
            self.emit_warning(format!("grok: could not switch to {desired} mode"), Some(json!({ "error": error.message() })));
        }
    }

    async fn apply_model_selection(self: &Rc<Self>, selection: &ModelSelection) {
        let state = GrokModelState {
            current_model_id: self.current_model_id.borrow().clone(),
            current_reasoning_effort: self.current_reasoning_effort.borrow().clone(),
        };
        let Some(update) = resolve_grok_model_update(Some(selection), &state) else { return };
        let key = format!("{}\0{}", update.model_id, update.meta.as_ref().map_or("", |meta| &meta.reasoning_effort));
        if self.refused_models.borrow().contains(&key) {
            return;
        }
        let mut params = json!({ "sessionId": self.session_id(), "modelId": update.model_id });
        if let Some(meta) = &update.meta {
            params["_meta"] = json::to_value(meta);
        }
        match self.request_within_probe("session/set_model", params).await {
            Ok(_) => {
                self.current_model_id.replace(Some(update.model_id));
                if let Some(meta) = update.meta {
                    self.current_reasoning_effort.replace(Some(meta.reasoning_effort));
                }
            }
            Err(error) => {
                if self.stopped.get() {
                    // The CLI is gone: its exit (or an open's error) is the report, not a model it could not switch to.
                    return;
                }
                // A rejected model must not fail the turn: the session keeps the model it has and the user is told which one it is, once.
                if error.downcast_ref::<AcpRpcError>().is_some_and(|rpc| rpc.code == ACP_ERROR_CODES.invalid_params) {
                    self.refused_models.borrow_mut().insert(key);
                }
                let message = format!("grok: could not switch model to {}", update.model_id);
                self.emit_warning(message, Some(json!({ "error": error.message() })));
            }
        }
    }

    async fn request_within_probe(&self, method: &str, params: Value) -> Result<Value> {
        self.peer()?.request(method, Some(params), AcpRequestOptions::timeout(AGENT_HOST_DEADLINES.probe_ms)).await
    }

    // Liveness
    //
    // **The turn liveness watchdog is the HOST's, not the adapter's.** `orchestration/turn_watchdog.rs` runs it for every adapter off the same
    // runtime event stream, and calls `interrupt_turn` on a stall. Two watchdogs on identical windows race: both fire, the turn is settled twice and
    // the user sees two terminal rows. So there is none here: the adapter's duty is only to emit the events the host's watchdog reads
    // (`turn.started`, `content.delta`, the `item.*` tool lifecycle, `request.opened` / `request.resolved` for the pause) and to honour the
    // `interrupt_turn` that follows, which [`Self::interrupt`] does.

    fn on_stderr(self: &Rc<Self>, line: &ClassifiedStderrLine) {
        if line.class == StderrLineClass::Error {
            self.emit_body(RuntimeEventBody::RuntimeError(RuntimeErrorPayload::new(line.text.clone(), RuntimeErrorClass::ProviderError)));
            return;
        }
        self.emit_warning(line.text.clone(), None);
    }

    // Exit

    fn on_exit(self: &Rc<Self>, reason: &ChildExitReason, stderr_tail: &str) {
        if !self.announced.get() {
            // The open failed, or is failing: `start` fails, and that error is the whole report, which the host writes. An exit row here read as a
            // crash of a session that never ran. Nothing can be open yet: no turn, no card, no task.
            self.exit_before_open.replace(Some(ExitBeforeOpen { reason: reason.clone(), stderr_tail: stderr_tail.to_owned() }));
            self.stopped.set(true);
            self.stop_leftovers().detach();
        } else if self.stopped.get() && self.host_initiated_stop.get() {
            // Already settled by `stop`, which awaits this same sweep.
            self.emit_exited(reason, true);
            self.stop_leftovers().detach();
        } else {
            self.stopped.set(true);
            self.settle_everything_for_exit(reason, stderr_tail);
            self.emit_exited(reason, false);
            // The rows above closed every task `stopped`; this makes it so: the helpers, and the user's work when the user is ending the session (an
            // exit on the cancel of its card, [`Self::prepare_user_end`]). Started before `on_closed`, so the adapter's teardown can wait for it.
            self.sweep_leftovers().detach();
        }
        if let Some(on_closed) = &self.options.on_closed {
            on_closed(self);
        }
    }

    /// §3.1: a dead child never leaves a running turn. The in-flight turn is settled, every open call and then every live task is closed and every
    /// parked request is failed, all BEFORE `session.exited`.
    fn settle_everything_for_exit(self: &Rc<Self>, reason: &ChildExitReason, stderr_tail: &str) {
        // A capture in flight lets go (its call completes without its app) and every frame that waited for it is handled now, in order.
        self.frames.close();
        // What the CLI streamed for its own prompts still waiting for a turn is kept: it joins the open turn, in order, before that turn settles.
        self.wakes.drop_waiting("the agent process exited");
        let turn = self.active_turn();
        let tail = str16::trim(stderr_tail);
        let detail = if tail.is_empty() { String::new() } else { format!("\n{tail}") };

        // Before `session.exited`: each card's one row is emitted as it is withdrawn, never by the handler, which resumes only after this returns.
        self.withdraw_pending_requests();

        self.emit_all(self.normalizer.fail_open_tools("The agent process exited."));
        // Its work runs on past it, unless the user was ending the session, whose stop sweeps it ([`Self::stop`]).
        let notes = if self.ending_by_user.get() { GrokStopNotes::default() } else { EndCause::Exit.notes() };
        self.emit_all(self.normalizer.stop_background_tasks(notes));

        if let Some(turn) = turn.filter(|turn| !turn.settled.get()) {
            let outcome = exit_outcome(reason, self.host_initiated_stop.get());
            let failure = (outcome.status == RuntimeSessionState::Error)
                .then(|| format!("The agent process {}.{detail}", outcome.reason.as_deref().unwrap_or("exited")));
            turn.settled.set(true);
            let settled = GrokTurnOutcome { usage: self.normalizer.turn_usage(), ..Default::default() };
            self.emit_event(self.normalizer.turn_completed(&turn.turn_id, &settled, failure.as_deref()));
            self.active_turn.take();
        }
    }

    fn emit_exited(self: &Rc<Self>, reason: &ChildExitReason, host_initiated: bool) {
        let outcome = exit_outcome(reason, host_initiated || self.host_initiated_stop.get());
        let failed = outcome.status == RuntimeSessionState::Error;
        self.status.set(if failed { ProviderSessionStatus::Error } else { ProviderSessionStatus::Stopped });
        self.last_error.replace(if failed { outcome.reason.clone() } else { None });
        self.touch();
        let mut changed = SessionStateChangedPayload::new(outcome.status);
        changed.reason = outcome.reason.clone();
        self.emit_body(RuntimeEventBody::SessionStateChanged(changed));
        // A fresh session can always be started from the persisted cursor; the host never respawns by itself (§3.1 "No restart backoff"). TS also
        // puts the stderr excerpt in the payload, as a `detail` its type does not have and nothing reads.
        let mut exited = SessionExitedPayload::new(true, outcome.exit_kind);
        exited.reason = outcome.reason;
        self.emit_body(RuntimeEventBody::SessionExited(exited));
    }

    // Leftovers

    /// What a child of the CLI is now: a helper until the session is announced, the user's work after.
    fn child_kind(&self) -> SessionKind {
        if self.announced.get() { SessionKind::Tasks } else { SessionKind::Helpers }
    }

    /// The helpers' sweep, and beside it the user's work: swept at the user's end, remembered at any other.
    async fn sweep_at_stop(self: &Rc<Self>, ended_by_user: bool) {
        let helpers = self.stop_leftovers();
        let tasks = if ended_by_user {
            self.stop_task_leftovers()
        } else {
            let session = self.clone();
            rt::spawn(async move { session.persist_task_sessions().await })
        };
        helpers.await;
        tasks.await;
    }

    /// Stop the user's work this launch left running: every process carrying its marker in a session [`Self::record_sessions`] recorded as a task's.
    /// Only a user's end calls it ([`Self::stop`]). Idempotent.
    fn stop_task_leftovers(self: &Rc<Self>) -> Promise<()> {
        if self.connection.borrow().is_none() || self.task_sessions.borrow().is_empty() {
            return Promise::resolved(());
        }
        if let Some(leftovers) = &*self.task_leftovers.borrow() {
            return leftovers.clone();
        }
        let sessions: Vec<RecordedSession> = self.task_sessions.borrow().values().cloned().collect();
        let session = self.clone();
        let sweep = rt::spawn(async move {
            let result = stop_leftover_processes(StopLeftoversOptions {
                launch_id: session.launch_id.clone(),
                scope: LeftoverScope { sessions, ..Default::default() },
                grace_ms: None,
            })
            .await;
            if result.found > 0 {
                session.options.logger.debug("grok: stopped the work the agent left running", Some(json::to_value(&result).into()));
            }
        });
        self.task_leftovers.replace(Some(sweep.clone()));
        sweep
    }

    /// Record the sessions the CLI's children lead, while it lives: as its helpers' while its session opens (as it reports its MCP servers booting,
    /// once `session/new` answered, and at any end before it was announced), as its work's as it reports the work and when its session ends after
    /// that; a session already a helper's stays one. The sweep takes only processes in a recorded session. Best-effort: a read that fails records
    /// nothing, and nothing is then swept for it. Whether new work was recorded.
    async fn record_sessions(&self, kind: SessionKind) -> bool {
        let pid = self.connection.borrow().as_ref().and_then(|connection| connection.pid());
        let Some(pid) = pid else { return false };
        let mut added = false;
        for session in record_child_sessions(pid).await {
            if kind == SessionKind::Helpers {
                self.helper_sessions.borrow_mut().insert(session.sid, session);
            } else if !self.helper_sessions.borrow().contains_key(&session.sid) && !self.task_sessions.borrow().contains_key(&session.sid) {
                self.task_sessions.borrow_mut().insert(session.sid, session);
                added = true;
            }
        }
        added
    }

    /// The CLI reported new work (a shell, a monitor): record its session now, while the CLI lives (a crash leaves nothing to read) and remember it
    /// for a later user end. One recording at a time.
    fn record_task_work(self: &Rc<Self>) {
        let (session, previous) = (self.clone(), self.task_recording.borrow().clone());
        let recording = rt::spawn(async move {
            after(previous).await;
            if !session.stopped.get() && session.record_sessions(SessionKind::Tasks).await {
                session.persist_task_sessions().await;
            }
        });
        self.task_recording.replace(recording);
    }

    /// The CLI reported its MCP servers booting (`_x.ai/mcp/servers_updated` and `init_progress` before `session/new` answers; `server_status` and
    /// `initialized` after it, fixture 31): while its session is still opening, record its children as helpers now. The recording after
    /// `session/new` answered comes too late for a CLI that dies first (fixture 31: `init_progress {connected: 0}` 70 ms before that answer).
    /// Whether every MCP server's process exists by the first report is not captured: each later report records again, adding what it finds. Only
    /// before the session is announced, when nothing of the user's can have run: after it, a child may be the user's work, which only the user's end
    /// may stop. One recording at a time.
    fn record_helpers_while_opening(self: &Rc<Self>) {
        if self.announced.get() || self.stopped.get() {
            return;
        }
        let (session, previous) = (self.clone(), self.helper_recording.borrow().clone());
        let recording = rt::spawn(async move {
            after(previous).await;
            if session.announced.get() {
                return;
            }
            let before = session.helper_sessions.borrow().len();
            session.record_sessions(SessionKind::Helpers).await;
            let sessions = session.helper_sessions.borrow().len();
            if sessions > before {
                let detail = json!({ "sessions": sessions });
                session.options.logger.debug("grok: recorded the agent's helpers while its session opened", Some(detail.into()));
            }
        });
        self.helper_recording.replace(recording);
    }

    /// Remember this launch's task sessions for a later user end.
    async fn persist_task_sessions(&self) {
        let sessions: Vec<RecordedSession> = self.task_sessions.borrow().values().cloned().collect();
        let Some(persist) = self.options.persist_task_sessions.as_ref().filter(|_| !sessions.is_empty()) else { return };
        if let Err(error) = persist(&self.launch_id, sessions).await {
            self.options.logger.warn("grok: could not remember the work the agent left running", Some((&error).into()));
        }
    }
}

impl ActiveTurn {
    /// A turn just opened, its provider's prompt id not known yet.
    fn new(turn_id: String, epoch: i64) -> Self {
        Self {
            turn_id,
            epoch: Cell::new(epoch),
            provider_prompt_id: RefCell::default(),
            settled: Cell::default(),
            interrupted: Cell::default(),
            outcome: RefCell::default(),
            wake_prompt_id: RefCell::default(),
            account_failure_reported: Cell::default(),
        }
    }
}

/// The MCP App capture's logger: the session's own, with `info` folded into `debug`.
struct CaptureLogger(Rc<dyn AdapterLogger>);
impl AdapterLogger for CaptureLogger {
    fn debug(&self, message: &str, detail: Option<LogDetail<'_>>) {
        self.0.debug(message, detail);
    }
    fn info(&self, message: &str, detail: Option<LogDetail<'_>>) {
        self.0.debug(message, detail);
    }
    fn warn(&self, message: &str, detail: Option<LogDetail<'_>>) {
        self.0.warn(message, detail);
    }
    fn error(&self, message: &str, detail: Option<LogDetail<'_>>) {
        self.0.error(message, detail);
    }
}

/// `previous.then(…)`: what follows runs on a later step even when `previous` is already settled.
async fn after(previous: Promise<()>) {
    if previous.is_settled() {
        rt::promise::after_microtasks(1).await;
    } else {
        previous.await;
    }
}

/// `{ source, method, payload }`: the frame a card or a plan came from.
fn raw_frame(source: &str, method: &str, payload: Value) -> RuntimeEventRaw {
    RuntimeEventRaw { source: RuntimeEventRawSource::from(source), method: Some(method.to_owned()), message_type: None, payload }
}

/// A cursor that fails its shape check means "no resume", **never** an error.
fn parse_grok_resume_cursor(value: Option<&Value>) -> Option<GrokResumeCursor> {
    let record = json::record(value)?;
    if record.get("schemaVersion").and_then(Value::as_f64) != Some(GROK_RESUME_SCHEMA_VERSION as f64) {
        return None;
    }
    trimmed(record.get("sessionId")).map(GrokResumeCursor::of)
}

/// A string with something in it, trimmed.
fn trimmed(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).map(str16::trim).filter(|text| !text.is_empty())
}

fn current_model_id_of(model_state: Option<&Value>) -> Option<String> {
    trimmed(model_state?.get("currentModelId")).map(str::to_owned)
}

fn current_effort_of(model_state: Option<&Value>, model_id: Option<&str>) -> Option<String> {
    let model_id = model_id?;
    let models = model_state?.get("availableModels")?.as_array()?;
    let model = models.iter().find(|model| model.get("modelId").and_then(Value::as_str) == Some(model_id))?;
    trimmed(model.get("_meta")?.get("reasoningEffort")).map(str::to_owned)
}
