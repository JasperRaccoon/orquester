//! Port of apps/daemon/src/agent-host/adapter.ts
//!
//! Agent host: the adapter interface (spec §4.1).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Services/ProviderAdapter.ts` (`ProviderAdapterShape`).
//!
//! Complexity belongs at this boundary: orchestration records intent and state without knowing which provider runs a thread, and
//! every protocol, account, permission and capability difference is normalised here rather than spread through the routes and the
//! client. The rules below are enforced by the orchestration layer so no adapter can forget them.
use super::boxes::AgentHostBoxes;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_agent_host_session_tools_2::agent_host::session_tools::{SessionToolsGrantContext, SessionToolsHost};
use orq_agent_host_support_1::agent_host::host_protocol::{HostThreadBox, HostThreadProfile, HostThreadServerPool};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    APPROVAL_FEEDBACK_MAX_CHARS, AccountHome, AdapterCapabilities, AgentAdapterId, AgentGoal, ApprovalDecision, AttachmentRef, InteractionMode,
    McpAppCallToolResult, ModelSelection, ProviderSession, ProviderSnapshot, RuntimeEvent, RuntimeMode, Skill, SlashCommand, ThreadSnapshot,
};
use orq_config_3::config_pkg::IdleCompactionMode;
use rt::abort::AbortSignal;
use rt::console::{Logged, inspect, inspect_fields};
use rt::date::Date;
use rt::{Env, Error, ErrorClass, LocalBoxFuture, Promise, Result, str16};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::borrow::Cow;
use std::rc::Rc;

// Operation inputs

/// What [`AgentAdapter::start_session`] starts. Registry `args` are the terminal launcher's flags; a chat launch never sees them.
/// Permissions come only from `runtime_mode`.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StartSessionInput {
    pub thread_id: String,
    pub cwd: String,
    /// The PROJECT ROOT the daemon validated (the `<workspacesDir>/<ws>/<project>` dir the tab belongs to), never a subdirectory.
    /// Any per-project pooling keys on **this**, not on `cwd`: OpenCode runs one `opencode serve` per project (§3.2), and a thread
    /// opened on a subdirectory would otherwise spawn a second server for the same checkout. `None`: fall back to `cwd`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_path: Option<String>,
    pub home: AccountHome,
    /// The keyed provider server this thread runs on, from its `launch.json`. Read only by an adapter that shares one server between
    /// threads (OpenCode: the server for `(project_path, server_pool.key)`, started with the pool's env on top of the launcher env).
    /// `None`: the project's global server.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_pool: Option<HostThreadServerPool>,
    /// The Agent Profile this thread launches with (spec 2026-10-18), from its `launch.json`. Present on EVERY start of a profile
    /// thread: create, resume, a crash restart, a host restart's rehydrate, an identity switch's restart and a fork's child. `None`:
    /// Global. An adapter that supports profiles reads its section with `load_profile_manifest` (`adapters/profile_manifest.rs`),
    /// which fails when the prepared directory cannot be launched from: the start must then FAIL, never fall back to Global.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<HostThreadProfile>,
    /// boxes: the project lives in a box (spec 2026-10-19 §8.5), on EVERY start: the CLI runs there, prepared by
    /// `AdapterContext.boxes`' `launch`. `None`: this machine. An adapter must never start a box thread's CLI here instead.
    #[serde(rename = "box", skip_serializing_if = "Option::is_none")]
    pub box_: Option<HostThreadBox>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub model_selection: ModelSelection,
    pub runtime_mode: RuntimeMode,
    /// The user's autocompact limits for this adapter's models, in tokens by `ProviderModel.auto_compact.key`. A model that is not in
    /// it keeps the CLI's own limit. OpenCode reads [`AdapterContext::auto_compact_limits`] instead: its limits belong to the shared
    /// server, not to one thread.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_compact_limits: Option<IndexMap<String, i64>>,
    /// The adapter's own cursor from `meta.json`: each adapter owns its shape and it is the only thing persisted for resume. A cursor
    /// that fails its own shape check means "no resume".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_cursor: Option<Value>,
    /// Opening for rewind: starting a fresh conversation cannot satisfy this operation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_resume: Option<bool>,
    /// The goal the host's fold holds for this thread, without its `updated_at` (goals §4.6, §5.3). An adapter seeds the goal it tracks
    /// from it, so it emits `thread.goal.updated` only for a real change: a resumed provider repeating the goal the thread already shows
    /// is not one. `Some(None)`: the fold has no goal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub known_goal: Option<Option<AgentGoal>>,
    /// `Some(true)` only when this start restarts the session for an account switch (goals §4.6, §5.3). A goal can live in the old
    /// account's home (Codex's `goals_1.sqlite`), so the new session may not know it: the adapter then re-creates `known_goal` rather
    /// than reporting it cleared.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub carry_goal: Option<bool>,
    /// The host will ask for [`AgentAdapter::read_thread`] right after this start to replay a resumed thread's history (E6). An adapter
    /// whose history read is slow may begin it now and answer that call from it. Purely a hint: ignoring it is correct.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefetch_history: Option<bool>,
}
impl StartSessionInput {
    /// The required fields; every other one absent.
    pub fn new(thread_id: impl Into<String>, cwd: impl Into<String>, home: AccountHome, model_selection: ModelSelection, runtime_mode: RuntimeMode) -> Self {
        Self {
            thread_id: thread_id.into(),
            cwd: cwd.into(),
            project_path: None,
            home,
            server_pool: None,
            profile: None,
            box_: None,
            title: None,
            model_selection,
            runtime_mode,
            auto_compact_limits: None,
            resume_cursor: None,
            require_resume: None,
            known_goal: None,
            carry_goal: None,
            prefetch_history: None,
        }
    }
}

/// What [`AgentAdapter::send_turn`] sends.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SendTurnInput {
    pub thread_id: String,
    /// One flat string, already trimmed and bounds-checked by the host (§4.1), except a message-mode answer's echo (§6.2), which the
    /// host builds itself from the questions and answers and does not bound.
    pub input: String,
    /// References only, resolved by the host against the thread's attachments dir, each carrying the `size_bytes` the host STAT'd (never
    /// the size the client declared). The adapter hands its provider what it ingests natively and names every other file in an
    /// `Attached files:` block after the text (`adapters/attachment_lines.rs`, §4.1).
    pub attachments: Vec<AttachmentRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<ModelSelection>,
    pub interaction_mode: InteractionMode,
    /// §3.3 recovery. A `continuation` turn with no `input` and no attachments against an adapter that does not declare
    /// `promptless_turn_continuation` is a validation error, not a silently empty turn: the host checks that before calling.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub continuation: Option<bool>,
}

/// [`AgentAdapter::send_turn`]'s answer.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SendTurnResult {
    /// The provider's own turn id, stringified. Never host-minted.
    pub turn_id: String,
    /// Persisted to `meta.json` every time (§4.1 "Cursor per turn").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resume_cursor: Option<Value>,
}

/// A `/goal …` the HOST parsed (goals §4.6, §5.1), only ever handed to an adapter whose `capabilities.goals.command` is `host` (Codex).
/// Any other adapter receives `/goal …` as an ordinary turn, which its CLI parses.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum HostGoalCommand {
    Status,
    Set { objective: String },
    Edit { objective: String },
    Pause,
    Resume,
    Clear,
}
impl HostGoalCommand {
    /// `command.kind`.
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Set { .. } => "set",
            Self::Edit { .. } => "edit",
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Clear => "clear",
        }
    }
    /// `command.objective`, for `set` and `edit`.
    pub fn objective(&self) -> Option<&str> {
        match self {
            Self::Set { objective } | Self::Edit { objective } => Some(objective),
            _ => None,
        }
    }
}

/// [`AgentAdapter::goal_command`]'s answer.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GoalCommandResult {
    /// Human text for a visible `goal.status` row; "" when the provider's own updates tell the story.
    pub summary: String,
    /// A `resume` handed [`GoalCommandOptions::only_if_paused`] found the goal not paused, so nothing was sent: it was going already, or
    /// it ended, blocked or hit a limit, or there is none. `summary` is then "".
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub not_paused: bool,
}

/// What the host hands a `/goal …` besides the command itself (goals §4.6).
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GoalCommandOptions {
    /// The model the user picked in the composer together with the command, passed when it differs from the one the thread last ran. An
    /// adapter whose provider starts the goal's turns by itself (`capabilities.goals.continues_across_turns`, Codex) applies it BEFORE
    /// the goal request: those turns run on the thread's own settings, and the next turn the user sends would be too late. Best-effort:
    /// failing to apply it is logged and never fails the command. `None`: nothing changes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_selection: Option<ModelSelection>,
    /// Goals §5.7, `resume` only, the host's own resume of a goal it held for a deploy: set the goal going again only if the PROVIDER
    /// holds it `paused` as it answers. The host's fold can trail the provider, so the host cannot decide this itself; any other goal is
    /// left as it is and answered [`GoalCommandResult::not_paused`].
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub only_if_paused: bool,
}

/// The cut a rewind makes, by turn id (§5.5). `first_removed_turn_id` is the first turn that goes; `dropped_turn_ids` are every turn from
/// it onwards and `retained_turn_ids` every started turn before it, both in start order. Ids are the fold's, the provider's own turn ids
/// (§5.1), so an adapter can look them up in its own turn list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RollbackTarget {
    pub first_removed_turn_id: String,
    pub dropped_turn_ids: Vec<String>,
    pub retained_turn_ids: Vec<String>,
}

/// Thread lineage (spec 2026-10-14 §6): which turns of the SOURCE thread a fork keeps, in the source fold's turn ids, as for a
/// [`RollbackTarget`]. `retained_turn_ids` is never empty (a fork that keeps nothing is a fresh thread, and the host never asks for one);
/// `first_removed_turn_id` is the first started turn after them, or `None` when the fork keeps the whole conversation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForkCut {
    pub retained_turn_ids: Vec<String>,
    pub first_removed_turn_id: Option<String>,
}

/// [`AgentAdapter::session_catalog`]'s answer.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCatalog {
    pub slash_commands: Vec<SlashCommand>,
    pub skills: Vec<Skill>,
}

/// [`AgentAdapter::fork_conversation`]'s input.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForkConversationInput {
    /// The thread whose conversation is copied. Its live session, if any, is never touched.
    pub source_thread_id: String,
    /// The SOURCE's resume cursor: its binding's, else its head's.
    pub source_resume_cursor: Value,
    /// The new thread the fork is for; the answered cursor belongs to it.
    pub thread_id: String,
    /// The project root, for an adapter that pools by project (OpenCode).
    pub project_path: String,
    pub cwd: String,
    /// The SOURCE's account home. A provider's resume identity stays in the home that created it, so the fork is written there and the
    /// child runs there.
    pub home: AccountHome,
    /// The CHILD's keyed server ([`StartSessionInput::server_pool`]), for an adapter that forks on a shared server: the fork is made where
    /// the child will run. `None`: the global server.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_pool: Option<HostThreadServerPool>,
    /// The CHILD's Agent Profile ([`StartSessionInput::profile`]): the parent's unless the fork request named another. `None`: Global.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<HostThreadProfile>,
    /// boxes: the box the SOURCE's conversation lives in; the fork is made there.
    #[serde(rename = "box", skip_serializing_if = "Option::is_none")]
    pub box_: Option<HostThreadBox>,
    pub cut: ForkCut,
}

/// [`AgentAdapter::fork_conversation`]'s answer: the cursor the child thread starts from.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ForkConversationResult {
    pub resume_cursor: Value,
}

/// [`AgentAdapter::respond_to_approval`]'s options.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalResponseOptions {
    /// A decline the user's next message redirects; see [`APPROVAL_REDIRECT_MESSAGE`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub redirect: Option<bool>,
    /// The user's own words, for a subagent's request on an adapter with `approval_feedback_to_subagents`: the denial carries them
    /// (trimmed, capped at [`APPROVAL_FEEDBACK_MAX_CHARS`]) in place of [`APPROVAL_REDIRECT_MESSAGE`], so the subagent that asked reads
    /// them. Only with `decline`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feedback: Option<String>,
}

/// [`AgentAdapter::respond_to_user_input`]'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct UserInputResponseOptions {
    /// The HOST's cancel (a Stop, the session's stop, a closed tab): nobody answered, and `answers` is then `{}`. An adapter whose
    /// provider has a cancel of its own answers with it (Grok's `{outcome: "cancelled"}`, where `{}` reached the CLI as an empty answer),
    /// and every other one answers `{}`. A user's answer, an empty one or a skip included, never carries it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cancel: Option<bool>,
}

/// [`AgentAdapter::stop_session`]'s options.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StopSessionOptions {
    /// The user ended the session (the session stop command or a closed tab) rather than the host restarting it for a thread that goes on
    /// or tearing down (a drain-restart included). An adapter whose provider leaves the processes its work started running past its own
    /// exit stops them only then (Grok): a deploy must never kill running work. Every other adapter ignores it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_by_user: Option<bool>,
}

/// [`AgentAdapter::recycle_idle_servers`]'s answer: servers stopped by the call, and the ones left to recycle when idle.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RecycleIdleServersResult {
    pub recycled: i64,
    pub deferred: i64,
}

/// [`AgentAdapter::refresh_snapshot`]'s input.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RefreshSnapshotInput {
    /// Scopes the per-directory overlay of §4.6.4.
    pub cwd: Option<String>,
    /// The account the snapshot should describe. Without it the probe runs under the HOST's identity, so `auth`, the subscription label
    /// and the usage windows report the daemon user's own login rather than the identity a thread runs under.
    pub home: Option<AccountHome>,
    /// The last snapshot, on automatic probes. A provider whose model list needs a disposable session may only discover it on an explicit
    /// refresh.
    pub background: Option<ProviderSnapshot>,
}

/// The user's words as an approval's denial: trimmed and capped. `None` when nothing is left.
pub fn approval_feedback_text(feedback: Option<&str>) -> Option<String> {
    let trimmed = str16::trim(feedback.unwrap_or_default());
    if trimmed.is_empty() {
        return None;
    }
    Some(if str16::len(trimmed) > APPROVAL_FEEDBACK_MAX_CHARS { str16::slice(trimmed, 0, APPROVAL_FEEDBACK_MAX_CHARS as i64).to_string() } else { trimmed.to_owned() })
}

/// The denial a redirect hands a provider that takes one: the agent must not retry the declined action, and the user's message, steered
/// in right after, is its new instruction.
pub const APPROVAL_REDIRECT_MESSAGE: &str = "The user declined this request and sent a new message instead. Do not retry it; follow the user's new message.";

// The interface

/// Which of [`AgentAdapter`]'s optional methods an adapter has: what TS asks as `adapter.stopTask !== undefined`. Read it before calling
/// one; calling an absent one fails with a `TypeError`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AdapterMethods {
    pub start_rewound_session: bool,
    pub background_tasks: bool,
    pub stop_task: bool,
    pub session_catalog: bool,
    pub goal_command: bool,
    pub project_history: bool,
    pub fork_conversation: bool,
    pub prepare_user_end: bool,
    pub sweep_ended_session: bool,
    pub recycle_idle_servers: bool,
}

fn absent<T: Clone + 'static>(name: &str) -> Promise<Result<T>> {
    Promise::resolved(Err(absent_error(name)))
}
fn absent_error(name: &str) -> Error {
    Error::type_error(format!("adapter.{name} is not a function"))
}

/// The adapter's canonical event stream. One consumer: the host's ingestion.
#[async_trait(?Send)]
pub trait RuntimeEventStream {
    /// The next event, `None` at the end; an error ends the stream. A call whose future is dropped loses no event.
    async fn next(&self) -> Result<Option<RuntimeEvent>>;
    /// `return()`: the consumer broke out of its loop. A queue that closes with its consumer does so here.
    fn return_(&self) {}
}

/// One adapter serves one provider, and is used as `Rc<dyn AgentAdapter>`.
///
/// **Calls start at once.** A method that answers a [`Promise`] has done everything up to its first wait when it returns, and runs to its
/// end whether or not the promise is awaited or a deadline gave up on it. An implementer keeps a `Weak` of itself and answers with
/// `rt::spawn`.
///
/// **Interface rules** (§4.1), enforced by orchestration:
///
/// - **Cursor per turn.** `send_turn`'s returned cursor is persisted every time. Claude also refreshes it on every assistant message.
/// - **Steering.** `send_turn` while a turn is active reuses the active turn id and injects into the running loop. It is neither an error
///   nor a second turn.
/// - **Settle before interrupt.** Every pending approval and user-input request is resolved with `cancel` and emitted as
///   `request.resolved` / `user-input.resolved` **before** `interrupt_turn` or `stop_session` reaches the provider: a transport that
///   answers server requests inline on its read loop is blocked by an open prompt, so cancelling after the interrupt RPC deadlocks Stop
///   exactly when a card is open (§3.1).
/// - **Interrupt has two scopes.** With a `turn_id` it carries the turn the user pressed Stop on and is a no-op when that turn is no longer
///   the active one, so a Stop that races a settling turn cannot kill the next one. **Without** one it is session-scoped and is valid with
///   no turn running (§6.2): it is the only way to stop background work, and it stops ALL of it (every live subagent, background shell and
///   watch loop), closing each with `task.completed {status:"stopped"}` so the roster and the liveness registry clear. Returning early
///   there leaves the client's "Stopping…" latch set forever.
/// - **Lazy recovery.** `send_turn` on a thread with no live session starts one from the persisted cursor first.
/// - **Two-phase rollback.** The checkpoint service's `assert_rollback_supported` runs after the revert's turn-count validation and **before anything on disk, in the
///   ref store or in the provider is touched** (§5.5 step 2).
/// - **A running state never outlives its process.** Before `session.exited` is emitted the adapter settles the in-flight turn
///   (`interrupted` when the stream simply ended, `failed` with the first captured failure when it ended in error), closes every live task
///   with `task.completed {status: "stopped"}`, and fails every request still parked on that transport (§3.1).
/// - **Every step that waits on a child has a deadline** (§3.1, `support/deadline.rs`); an expired one kills the child rather than leaving
///   the thread `starting` forever.
/// - **An unknown frame is surfaced, never dropped by a catch-all** (§10): the fallback emits `runtime.warning`, which never ends an active
///   turn.
pub trait AgentAdapter {
    fn id(&self) -> AgentAdapterId;
    fn capabilities(&self) -> Rc<AdapterCapabilities>;
    /// Which optional methods this adapter has. Default: none.
    fn methods(&self) -> AdapterMethods {
        AdapterMethods::default()
    }

    /// Start (or resume) a thread's provider session.
    fn start_session(&self, input: StartSessionInput) -> Promise<Result<ProviderSession>>;
    /// Optional. File-backed providers can cut a stopped chat before launching its replacement.
    fn start_rewound_session(&self, _input: StartSessionInput, _target: RollbackTarget) -> Promise<Result<ProviderSession>> {
        absent("startRewoundSession")
    }
    fn send_turn(&self, input: SendTurnInput) -> Promise<Result<SendTurnResult>>;

    fn interrupt_turn(&self, thread_id: &str, turn_id: Option<&str>) -> Promise<Result<()>>;
    /// T3 names it `respondToRequest`; same contract.
    ///
    /// `options.redirect` (only with `decline`): the user sent a message over the card, which the host steers into the turn right after this
    /// answer. A provider that takes a reason with a denial is told so ([`APPROVAL_REDIRECT_MESSAGE`]: Claude's deny `message`, OpenCode's
    /// reject `message`); the others decline as usual (Codex `decline`, Grok `reject_once`) and the steer carries the message.
    ///
    /// `options.feedback` (a subagent's request, on an adapter with `approval_feedback_to_subagents`): the user's own words are the denial,
    /// because nothing is steered into the subagent. Codex and Grok have no such channel: their subagent gets the plain decline, and the host
    /// steers the message into the main agent.
    fn respond_to_approval(&self, thread_id: &str, request_id: &str, decision: ApprovalDecision, options: ApprovalResponseOptions) -> Promise<Result<()>>;
    /// Attachments are folded into the answer text by the host before this call.
    fn respond_to_user_input(&self, thread_id: &str, request_id: &str, answers: Map<String, Value>, options: UserInputResponseOptions) -> Promise<Result<()>>;
    fn compact(&self, thread_id: &str) -> Promise<Result<()>>;
    /// Optional, present only when `capabilities.supports_background_tasks`: move one running tool call (`tool_use_id`) or every foreground
    /// task to the background, so the turn continues while the command keeps running (the user's Ctrl+B). `false` when the provider had
    /// nothing to move.
    fn background_tasks(&self, _thread_id: &str, _tool_use_id: Option<&str>) -> Promise<Result<bool>> {
        absent("backgroundTasks")
    }
    /// Optional, present only when `capabilities.supports_task_stop`: stop ONE live background task by the id its roster row carries,
    /// leaving the turn and every other task running. The host checks that the roster lists the task live before calling. Resolving means
    /// the provider accepted the stop; the task's own `task.completed` (`stopped`) closes its row.
    fn stop_task(&self, _thread_id: &str, _task_id: &str) -> Promise<Result<()>> {
        absent("stopTask")
    }
    /// Optional. The commands and skills the thread's LIVE session loaded: what an Agent Profile chat's composer offers instead of the
    /// provider's Global catalog. `None`: no live session, or it has not reported one yet. Never starts a session; bounded reads only; never
    /// fails for a provider that cannot answer (it answers `None`).
    fn session_catalog(&self, _thread_id: &str) -> Promise<Result<Option<SessionCatalog>>> {
        absent("sessionCatalog")
    }
    /// Optional, present exactly when `capabilities.goals.command` is `host`: run a host-parsed `/goal …` (goals §4.6, §5.1). The goal itself
    /// moves only through this adapter's `thread.goal.updated` events, never through the result; a provider error fails with the provider's
    /// message.
    fn goal_command(&self, _thread_id: &str, _command: HostGoalCommand, _options: GoalCommandOptions) -> Promise<Result<GoalCommandResult>> {
        absent("goalCommand")
    }
    fn read_thread(&self, thread_id: &str) -> Promise<Result<ThreadSnapshot>>;

    /// Optional. Project a [`ThreadSnapshot`], the provider's OWN transcript, into the §4.2 event union, so a resumed thread has a timeline:
    /// a resume replays nothing onto the message stream. The turns' items are opaque by contract, so only the adapter can project them. The
    /// host calls this once, at session start, for a thread that resumes from a cursor and has no items of its own.
    ///
    /// Every event carries `raw.source = HISTORICAL_RAW_SOURCE`: ingestion persists it while a consumer must not let it raise attention, fire
    /// a push or move a live turn.
    ///
    /// Per historical turn: one `turn.started`, the turn's `item.completed` rows (`user_message` / `assistant_message` with their final text,
    /// tool items under their tool-lifecycle item type), then one `turn.completed {state: "completed"}` whose `token_usage` is `unavailable`.
    ///
    /// Pure and synchronous: the reading already happened in `read_thread`. Without it the host says so in the timeline rather than
    /// rendering an empty thread.
    fn project_history(&self, _snapshot: &ThreadSnapshot) -> Result<Vec<RuntimeEvent>> {
        Err(absent_error("projectHistory"))
    }
    /// §5.5 step 3: drop the last `num_turns` turns of the provider's conversation.
    ///
    /// `target` names the same cut by turn ID. An adapter that can resolve ids MUST prefer them: `num_turns` is counted over the host's fold,
    /// and a provider whose own turn list is longer or shorter would land a count-based cut on the wrong turn without refusing. An id it
    /// cannot resolve is a refusal, never a guess. `target` is absent only from a caller that predates it.
    ///
    /// Answers the replacement session when the provider forked, so its cursor survives an immediate restart. An in-place rewind needs no
    /// further read: the host already holds the retained history.
    fn rollback_thread(&self, thread_id: &str, num_turns: i64, target: Option<RollbackTarget>) -> Promise<Result<Option<ProviderSession>>>;

    /// Optional. Thread lineage (spec 2026-10-14 §6): copy a thread's provider conversation, through `input.cut`, into a NEW provider
    /// conversation and answer the resume cursor the child thread starts from.
    ///
    /// Never moves the source: its session, cursor and binding stay as they are, and a source mid-turn is fine as long as the cut keeps only
    /// settled turns (the host checks). A refusal fails before anything is written where the provider allows it. Present only where the
    /// provider has a native fork (Claude, Codex, OpenCode); the host hands the conversation over as a transcript otherwise (Grok).
    fn fork_conversation(&self, _input: ForkConversationInput) -> Promise<Result<ForkConversationResult>> {
        absent("forkConversation")
    }

    fn list_sessions(&self) -> Vec<ProviderSession>;
    fn has_session(&self, thread_id: &str) -> bool;
    /// Whether a background task this adapter reported (a background shell, a watch loop, a subagent) is still running: `Some(true)` it runs
    /// (however long it has said nothing), `Some(false)` it is gone, `None` the adapter cannot tell (the default). The host's liveness
    /// registry asks it on every read, so it must be cheap, and it decides what a deploy's drain waits on: a running shell is never read as
    /// done because it fell silent. Without it every task is bounded by time (`UNCHECKED_BACKGROUND_TTL_MS`).
    fn background_task_live(&self, _thread_id: &str, _task_id: &str) -> Option<bool> {
        None
    }
    /// Whether the thread's live session asks for a fresh provider process, resuming the same conversation: the host then restarts it on the
    /// send path exactly as for a launch change, cursor carried, and only at an idle point; a busy send goes into the live session and the
    /// next idle one asks again. Claude: a per-task Stop reached a subagent, whose resume the live CLI refuses until it restarts (spec
    /// 2026-11-14 §2).
    fn wants_session_restart(&self, _thread_id: &str) -> bool {
        false
    }
    fn stop_session(&self, thread_id: &str, options: StopSessionOptions) -> Promise<Result<()>>;
    /// Optional. The user is ending the thread's live session and the host is about to answer its open cards with a cancel, which can end the
    /// provider before `stop_session` runs. Called FIRST, before any card is answered, so an adapter that must read what its provider started
    /// while it lives, or mark the end as the user's, does so now (Grok). Never the host's teardown or a restart.
    fn prepare_user_end(&self, _thread_id: &str) -> Promise<Result<()>> {
        absent("prepareUserEnd")
    }
    /// Optional. The user ended the thread's session, so stop what EARLIER launches of the thread left running that only a user's end may
    /// stop, live session or not (Grok: `support/leftover_work.rs`). Called after `stop_session` with `ended_by_user` when a session was
    /// live, and on its own when none was.
    fn sweep_ended_session(&self, _thread_id: &str) -> Promise<Result<()>> {
        absent("sweepEndedSession")
    }
    /// Optional, OpenCode only (agent profile §4.8, `POST /opencode/recycle-idle`): restart the long-lived provider servers so the next turn
    /// reads config the agent profile just wrote. A server with nothing running is stopped now, one with work running when it next goes idle;
    /// running turns are never disturbed and no thread's session binding or cursor moves. `pool_key` narrows it to the servers started for
    /// that key ([`StartSessionInput::server_pool`]); `None`: every server.
    fn recycle_idle_servers(&self, _pool_key: Option<&str>) -> Promise<Result<RecycleIdleServersResult>> {
        absent("recycleIdleServers")
    }
    /// The host's teardown: never the user ending a session. Called twice by it (by the adapter's own listener on the host's abort signal,
    /// then by `main.rs`'s `stop()`), so no call may resolve before the stops an earlier call started have written their rows and done their
    /// work, and the event stream must end only after those rows: `stop()` then lets the consumer read the stream to its end (bounded), stops
    /// the orchestrator, and the process exits.
    fn stop_all(&self) -> Promise<Result<()>>;

    /// Driver-level probe. Probes never initiate authentication. The background refresh that keeps `installed`/`version`/`auth` current must
    /// never open a provider session (§6.3).
    fn refresh_snapshot(&self, input: RefreshSnapshotInput) -> Promise<Result<ProviderSnapshot>>;
    /// The PENDING snapshot (§3.2): what this provider looks like before anything has been probed in this host process. **Free of I/O**. It is
    /// never `status: "error"` (that would raise the client's "sign in again" toast for a provider nobody has looked at), and it carries the
    /// best model catalog the adapter can name without probing: a snapshot with no model is still unlaunchable (`adapters/pending.rs`).
    ///
    /// The registry never calls this on an adapter instance (it has none at construction time); it reads the same module-level function
    /// through `ADAPTER_PENDING_SNAPSHOTS`.
    fn pending_snapshot(&self, checked_at: &str) -> ProviderSnapshot;

    /// MCP Apps (spec 2026-10-14 §3): what an app a tool call produced may ask of its own MCP server, run through the thread's LIVE provider
    /// session, whose MCP client owns the connection and its credentials, so no server process is ever duplicated. Present only on an adapter
    /// whose provider exposes an MCP Apps UI resource and a way to reach the server (Codex, Grok); the host checks which app and which server
    /// before calling.
    fn mcp_apps(&self) -> Option<Rc<dyn AdapterMcpApps>> {
        None
    }

    /// The adapter's canonical event stream: the same one at every call. One consumer: the host's ingestion.
    fn events(&self) -> Rc<dyn RuntimeEventStream>;
}

/// One tool of an MCP server, as a live provider session lists it.
#[derive(Clone, Debug, PartialEq)]
pub struct AdapterMcpTool {
    pub name: String,
    /// `annotations.title`, when the server gave one.
    pub title: Option<String>,
    /// `annotations.readOnlyHint === true`; false when the provider does not say.
    pub read_only: bool,
    /// The tool's own `_meta` (its `ui.visibility` decides whether an app may call it).
    pub meta: Option<Value>,
    /// The MCP `Tool` definition as the provider reports it, handed to the app as `toolInfo`.
    pub definition: Value,
}

/// What [`AdapterMcpApps`] fails with when the thread has no live session: an app view never starts one (a provider session is the user's to
/// start).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpAppSessionUnavailableError {
    pub message: String,
}
impl McpAppSessionUnavailableError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}
impl Default for McpAppSessionUnavailableError {
    fn default() -> Self {
        Self::new("The agent's session is not running. Send a message to start it, then try again.")
    }
}
impl ErrorClass for McpAppSessionUnavailableError {
    fn name(&self) -> Cow<'static, str> {
        "McpAppSessionUnavailableError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
}

/// [`AdapterMcpApps::call_tool`]'s input.
#[derive(Clone, Debug, PartialEq)]
pub struct McpAppCallToolInput {
    pub server: String,
    pub tool: String,
    pub arguments: Map<String, Value>,
}

/// [`AdapterMcpApps::read_resource`]'s input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpAppReadResourceInput {
    pub server: String,
    pub uri: String,
}

/// [`AdapterMcpApps::read_resource`]'s answer.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct McpAppResourceContents {
    pub contents: Vec<Value>,
}

/// What one app tells the agent on its next turn ([`AdapterMcpApps::set_model_context`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct McpAppModelContext {
    pub server: String,
    pub tool: String,
    pub text: String,
}

/// [`AgentAdapter::mcp_apps`]. The calls start at once, as [`AgentAdapter`]'s do, and fail with [`McpAppSessionUnavailableError`] without a
/// live session.
pub trait AdapterMcpApps {
    /// The provider takes [`Self::set_model_context`] into the agent's next turn through an additive context channel (Codex's
    /// `additionalContext`). True exactly when `set_model_context` is implemented.
    fn model_context(&self) -> bool;
    fn list_tools(&self, thread_id: &str, server: &str) -> Promise<Result<Vec<AdapterMcpTool>>>;
    fn call_tool(&self, thread_id: &str, input: McpAppCallToolInput) -> Promise<Result<McpAppCallToolResult>>;
    fn read_resource(&self, thread_id: &str, input: McpAppReadResourceInput) -> Promise<Result<McpAppResourceContents>>;
    /// Replace what one app (`key`, its tool call's row) tells the agent on its next turn; `None` clears it.
    fn set_model_context(&self, _thread_id: &str, _key: &str, _context: Option<McpAppModelContext>) {}
}

// Context handed to every factory

/// The second argument of an [`AdapterLogger`] line.
#[derive(Clone, Debug)]
pub enum LogDetail<'a> {
    Error(&'a Error),
    Value(Value),
    /// An object with an error (or an `undefined`) among its fields: `{ threadId, error }`.
    Fields(Vec<(&'a str, Logged<'a>)>),
}
impl LogDetail<'_> {
    /// The detail as `console.error(line, detail)` prints it.
    pub fn text(&self) -> String {
        match self {
            Self::Error(error) => format!("{error:?}"),
            Self::Value(Value::String(text)) => text.clone(),
            Self::Value(value) => inspect(value),
            Self::Fields(fields) => inspect_fields(fields),
        }
    }
}
impl<'a> From<&'a Error> for LogDetail<'a> {
    fn from(error: &'a Error) -> Self {
        Self::Error(error)
    }
}
impl From<Value> for LogDetail<'_> {
    fn from(value: Value) -> Self {
        Self::Value(value)
    }
}

/// The host's logger. `detail` is what TS passes after the message: `Some((&error).into())`, `Some(json!({ … }).into())`.
pub trait AdapterLogger {
    fn debug(&self, message: &str, detail: Option<LogDetail<'_>>);
    fn info(&self, message: &str, detail: Option<LogDetail<'_>>);
    fn warn(&self, message: &str, detail: Option<LogDetail<'_>>);
    fn error(&self, message: &str, detail: Option<LogDetail<'_>>);
}

/// A seam, so log rotation and retention are testable against a set clock (§9).
pub trait Clock {
    fn now(&self) -> Date;
    /// ISO-8601, the only stamp format that reaches an event.
    fn now_iso(&self) -> String;
}

/// A seam, so an event log is byte-stable in a test (§9).
pub trait IdGen {
    fn event_id(&self) -> String;
    /// Message ids are minted by the host, never by the provider (§5.1).
    fn message_id(&self, prefix: &str) -> String;
    fn uuid(&self) -> String;
}

rt::string_enum! {
    /// [`StoreAttachmentInput::encoding`].
    pub enum AttachmentEncoding { Utf8 = "utf8", Base64 = "base64" }
}

/// What [`AdapterContext::store_attachment`] stores.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreAttachmentInput {
    /// Its extension is the id's suffix (`app.html` → `…-html`).
    pub name: String,
    pub mime_type: String,
    /// Text, written as UTF-8 with the thread's remembered secrets masked, or, with `Base64`, binary content written as it decodes.
    pub bytes: String,
    pub encoding: Option<AttachmentEncoding>,
}

/// What [`AdapterContext::build_env`] builds an environment for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildEnvInput {
    pub thread_id: String,
    pub home: AccountHome,
    /// The project root, for a child shared by a project rather than a thread.
    pub project_path: Option<String>,
    /// A `None` value is TS's `undefined`.
    pub extra_env: Option<IndexMap<String, Option<String>>>,
}

/// `(thread_id, attachment_id)` → the attachment's absolute path.
pub type ResolveAttachmentPath = Rc<dyn Fn(&str, &str) -> LocalBoxFuture<'static, Result<String>>>;
/// `(thread_id, input)` → the stored attachment's id.
pub type StoreAttachment = Rc<dyn Fn(&str, StoreAttachmentInput) -> LocalBoxFuture<'static, Result<String>>>;
/// [`AdapterContext::build_env`].
pub type BuildEnv = Rc<dyn Fn(BuildEnvInput) -> Result<Env>>;
/// `ref_id` → the binary's absolute path.
pub type ResolveBin = Rc<dyn Fn(&str) -> LocalBoxFuture<'static, Result<Option<String>>>>;

/// What every factory gets. A clone with some fields replaced is TS's `{ ...context, … }`. The function fields that are always there have a
/// method of the same name.
#[derive(Clone)]
pub struct AdapterContext {
    pub logger: Rc<dyn AdapterLogger>,
    pub clock: Rc<dyn Clock>,
    pub ids: Rc<dyn IdGen>,
    /// Resolve an [`AttachmentRef`] id to an absolute host path inside the thread's `attachments/` dir. Rejects an id that does not belong to
    /// this thread: an id names its owning thread by construction (§5.1).
    pub resolve_attachment_path: ResolveAttachmentPath,
    /// The thread's attachments dir, handed to Claude as an additional directory.
    pub attachments_dir: Rc<dyn Fn(&str) -> String>,
    /// Store bytes the ADAPTER produced as one of the thread's attachments (an MCP App's snapshot, spec 2026-10-14 §3; Codex's own generated
    /// image, design 2026-11-10 §9.4) and answer its id. `None`: nothing is captured.
    pub store_attachment: Option<StoreAttachment>,
    /// Append one untranslated provider frame to `raw.ndjson`. Best-effort and never blocking; transient delta frames are dropped by the
    /// writer (§3.1).
    pub log_raw_frame: Rc<dyn Fn(&str, &Value)>,
    /// Build the complete child environment (`support/env.rs`). Never a copy of the process's own.
    pub build_env: BuildEnv,
    /// Absolute path of the registry-resolved binary for a chat `ref_id`. Must be a real executable, not a shim or a bare name: the Claude SDK
    /// spawns the path directly, without a shell and without PATH resolution (§10).
    pub resolve_bin: ResolveBin,
    /// The session PATH, wider than the daemon's own.
    pub session_path: Rc<dyn Fn() -> String>,
    /// `<appdir>/tmp`: `/tmp` is unavailable under `ProtectSystem=strict`.
    pub tmp_dir: Rc<dyn Fn() -> String>,
    /// The thread's `leftover-work.json`: where an adapter whose provider leaves the user's work running past its own exit remembers each
    /// launch's task sessions until the user ends the thread's session (Grok). `None`: nothing is remembered, and a later user end sweeps only
    /// a live session.
    pub leftover_work_path: Option<Rc<dyn Fn(&str) -> String>>,
    /// Aborted when the host is shutting down; every adapter must honour it.
    pub signal: AbortSignal,
    /// Session tools (design `2026-10-14-agent-visuals-and-session-tools-design.md` §1): the thread-scoped `orquester` MCP server, its
    /// instruction block and its credentials. Present only when at least one toolkit is registered: without it an adapter attaches no server,
    /// adds no instructions and changes nothing it sends.
    pub session_tools: Option<Rc<dyn SessionToolsHost>>,
    /// boxes: agent CLIs in boxes (spec 2026-10-19 §8.5). A start whose input names `box_` launches through it; absent, such a start fails
    /// (never runs here instead).
    pub boxes: Option<Rc<dyn AgentHostBoxes>>,
    /// The idle-compaction mode (`resolve_idle_compaction`) a chat on `home` runs under, read from `app.json` at each call so a change applies
    /// at once. The Claude adapter reads it when the CLI asks its resume question: `off` answers "keep full history" without asking. `None`:
    /// the question is always asked.
    pub idle_compaction_mode: Option<Rc<dyn Fn(&AccountHome) -> LocalBoxFuture<'static, Result<IdleCompactionMode>>>>,
    /// The autocompact limits set for this adapter's models, read from `app.json` at each call: what
    /// [`StartSessionInput::auto_compact_limits`] carries, for a provider process that is not one thread's (OpenCode's server).
    pub auto_compact_limits: Option<Rc<dyn Fn() -> LocalBoxFuture<'static, Result<IndexMap<String, i64>>>>>,
}
impl AdapterContext {
    pub fn resolve_attachment_path(&self, thread_id: &str, attachment_id: &str) -> LocalBoxFuture<'static, Result<String>> {
        (self.resolve_attachment_path)(thread_id, attachment_id)
    }
    pub fn attachments_dir(&self, thread_id: &str) -> String {
        (self.attachments_dir)(thread_id)
    }
    pub fn log_raw_frame(&self, thread_id: &str, frame: &Value) {
        (self.log_raw_frame)(thread_id, frame);
    }
    pub fn build_env(&self, input: BuildEnvInput) -> Result<Env> {
        (self.build_env)(input)
    }
    pub fn resolve_bin(&self, ref_id: &str) -> LocalBoxFuture<'static, Result<Option<String>>> {
        (self.resolve_bin)(ref_id)
    }
    pub fn session_path(&self) -> String {
        (self.session_path)()
    }
    pub fn tmp_dir(&self) -> String {
        (self.tmp_dir)()
    }
}
impl SessionToolsGrantContext for AdapterContext {
    fn session_tools(&self) -> Option<Rc<dyn SessionToolsHost>> {
        self.session_tools.clone()
    }
    fn warn(&self, message: &str, detail: Option<&Value>) {
        self.logger.warn(message, detail.map(|detail| detail.clone().into()));
    }
}

/// How the host acquires an adapter. Acquiring happens **before** the command gate opens (§3.1), so a factory may do real work (resolving a
/// binary, reading a manifest) but must not start a provider session.
pub type AdapterFactory = Rc<dyn Fn(AdapterContext) -> LocalBoxFuture<'static, Result<Rc<dyn AgentAdapter>>>>;
