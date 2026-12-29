//! Port of apps/daemon/src/agent-host/adapters/claude/session.ts
//!
//! Claude adapter: one live session per thread.
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/ClaudeAdapter.ts` (`startSession`, `sendTurn`, `interruptTurn`,
//! `stopSessionInternal`, `handleStreamExit`, `canUseTool`, `handleAskUserQuestion`, `handleResumeDialog`), without Effect.
//!
//! One `query()` per thread, with a streaming input kept open across turns. The message loop **never breaks**: ending it early closes the query
//! and kills the CLI, so a stop always goes through [`ClaudeSession::teardown`].
//!
//! The class is one struct with its methods split by concern: `start` (the launch, the handshake, the context meter, stderr), `stream` (the
//! message loop and what it reads off a raw frame), `background_shells` and `workflow_tails` (files tailed into the chat), `goals` (what only
//! the transcript knows), `teardown` (the one teardown, `stop`), `requests` (`canUseTool`, questions, the resume dialog, their answers),
//! `turns` (send, compact, interrupt, background work), `history` (the native transcript, the rewind), `message` (model, mode, skills, the user
//! message), `watchdog`. Its state is in `state` and in the fields below.
//!
//! **Shared state.** The session is an `Rc<ClaudeSession>`; each piece of its state is its own `Cell` or `RefCell`, copied out before any
//! callback, event or `.await`: `emit`, a settled card and every normaliser method re-enter it. Timers, the normaliser's callbacks and the SDK's
//! hold a `Weak`; the running message loop holds the session, which so lives until its stream has ended. A call that answers a [`Promise`] has
//! done everything up to its first wait when it returns, and runs to its end whether or not the promise is awaited.
mod background_shells;
mod goals;
mod history;
mod message;
mod requests;
mod start;
mod state;
mod stream;
mod teardown;
mod turns;
mod watchdog;
mod workflow_tails;

pub use history::ClaudeSessionRollback;
pub use teardown::ClaudeTeardownInput;
pub use turns::{ClaudeSendTurnInput, ClaudeSentTurn};

use self::goals::GoalTranscriptCheck;
use self::state::{BackgroundShellTail, HistoryPrefetch, PendingApproval, PendingUserInput, TranscriptWalk, WorkflowRunTails};
use super::box_launch::ClaudeBoxSession;
use claude_sdk::{EffortLevel, PermissionMode, Query, SDKUserMessage};
use indexmap::{IndexMap, IndexSet};
use orq_adapter_claude_1::agent_host::adapters::claude::usage::ClaudeScopedLimitNames;
use orq_adapter_claude_2::agent_host::adapters::claude::profile_launch::{ClaudeProfileLaunch, ClaudeProfileLaunchFiles};
use orq_adapter_claude_3::agent_host::adapters::claude::cursor::{
    BuildClaudeResumeCursorInput, ClaudeResumeCursor, build_claude_resume_cursor, claude_turn_boundaries_from_cursor,
};
use orq_adapter_claude_3::agent_host::adapters::claude::normalize::{ClaudeNormalizer, NormalizerOptions};
use orq_adapter_claude_4::agent_host::adapters::claude::config_dir::claude_config_dir;
use orq_adapter_claude_4::agent_host::adapters::claude::deps::ClaudeAdapterDeps;
use orq_adapter_claude_4::agent_host::adapters::claude::goal_transcript::{ClaudeGoalTranscript, ClaudeGoalTranscriptOptions};
use orq_adapters_1::agent_host::adapters::event_queue::{AsyncEventQueue, EventQueueOptions};
use orq_agent_host_boxes_1::agent_host::adapter::AdapterContext;
use orq_agent_host_boxes_1::agent_host::boxes::BoxLaunch;
use orq_agent_host_support_1::agent_host::support::stderr::{ClassifyOptions, StderrCapture};
use orq_agent_host_support_2::agent_host::support::provider_leftovers::ProviderLeftovers;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AccountHome, AgentGoal, ModelSelection, ProviderModel, ProviderSession, ProviderSessionStatus, RuntimeEvent, RuntimeMode, SlashCommand,
};
use rt::abort::AbortController;
use rt::time::Timer;
use rt::{Deferred, Env, Promise};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};

/// What a [`ClaudeSession`] runs on. Holds SECRETS (`env`, `profile_launch`, `box_`): no `Debug`.
#[derive(Clone)]
pub struct ClaudeSessionOptions {
    pub context: AdapterContext,
    pub deps: ClaudeAdapterDeps,
    pub thread_id: String,
    pub cwd: String,
    pub home: AccountHome,
    pub runtime_mode: RuntimeMode,
    pub model_selection: ModelSelection,
    pub models: Vec<ProviderModel>,
    pub executable_path: String,
    /// The complete child env; carries `CLAUDE_CONFIG_DIR` and nothing ambient.
    pub env: Env,
    pub resume_cursor: Option<ClaudeResumeCursor>,
    pub scoped_limit_names: ClaudeScopedLimitNames,
    /// Called synchronously, never with an empty batch.
    pub emit: Rc<dyn Fn(Vec<RuntimeEvent>)>,
    /// The session is over (`session.exited` is out). Handed the session, for the adapter to tell it from a later one of the thread.
    pub on_closed: Rc<dyn Fn(&Rc<ClaudeSession>)>,
    /// Marks the cached provider snapshot stale.
    pub on_usage_limits_stale: Option<Rc<dyn Fn()>>,
    /// `StartSessionInput::auto_compact_limits`: every model's, since a chat can switch models in-session.
    pub auto_compact_limits: Option<IndexMap<String, i64>>,
    /// The fold's goal; the session reports only what changes from it.
    pub known_goal: Option<AgentGoal>,
    /// Begin the resumed transcript's read during `start` (`StartSessionInput::prefetch_history`).
    pub prefetch_history: bool,
    /// An Agent Profile thread's launch (`profile_launch.rs`); absent = Global.
    pub profile_launch: Option<ClaudeProfileLaunch>,
    /// boxes (`box_launch.rs`): the CLI runs in this box. `cwd`, `env` and `executable_path` above stay the HOST's (the
    /// history and goal readers read the host's mirror); the query gets the box's, and its profile launch replaces `profile_launch`.
    pub box_: Option<ClaudeBoxSession>,
}

/// One live Claude CLI, driven through the SDK's query.
pub struct ClaudeSession {
    pub thread_id: String,
    pub normalizer: ClaudeNormalizer,

    me: Weak<ClaudeSession>,
    options: ClaudeSessionOptions,
    /// The SDK prompt, one per session: a turn is pushed onto it and `query()` is never re-made, so a steer goes into the running loop. Closing
    /// it ends the input; breaking out of the message loop instead kills the CLI (fixtures/claude README).
    prompt_queue: Rc<AsyncEventQueue<SDKUserMessage>>,
    pending_approvals: RefCell<IndexMap<String, PendingApproval>>,
    pending_user_inputs: RefCell<IndexMap<String, PendingUserInput>>,
    stderr: StderrCapture,

    query: RefCell<Option<Rc<dyn Query>>>,
    /// This launch's leftover sweep (local launches only).
    leftovers: RefCell<Option<Rc<ProviderLeftovers>>>,
    /// The handshake's `commands` (`catalog()`); unset until it answered.
    init_commands: RefCell<Option<Vec<SlashCommand>>>,
    record: RefCell<ProviderSession>,
    closed: Cell<bool>,
    /// The session's life, for its session-tool calls: a teardown aborts every call still in flight.
    session_tools_life: AbortController,
    /// The bare names of the session tools this session advertises now (none without the server).
    session_tool_names: RefCell<Rc<dyn Fn() -> Rc<IndexSet<String>>>>,
    /// One debug line per session for an unavailable context-usage request.
    context_usage_unavailable_logged: Cell<bool>,
    host_initiated_stop: Cell<bool>,
    stream_done: RefCell<Option<Promise<()>>>,
    turn_settled: RefCell<Option<Deferred<()>>>,
    watchdog: RefCell<Option<Timer>>,
    /// One live tail per background shell, keyed by task id.
    background_shells: RefCell<IndexMap<String, Rc<BackgroundShellTail>>>,
    /// Workflow agents' transcripts: coordinator task id → transcript path → tail.
    workflow_tails: RefCell<IndexMap<String, WorkflowRunTails>>,
    workflow_tail_timer: RefCell<Option<Timer>>,
    /// Every transcript read, one at a time: a poll and a drain must not share an offset.
    workflow_tail_work: RefCell<Promise<()>>,
    /// Epoch ms.
    last_activity_ms: Cell<i64>,
    has_open_tool: Cell<bool>,
    base_permission_mode: Cell<PermissionMode>,
    current_model: RefCell<Option<String>>,
    current_effort: Cell<Option<EffortLevel>>,
    /// The native session id to resume from, updated on every assistant message.
    resume_session_id: RefCell<Option<String>>,
    /// True when this session was started from a cursor, i.e. it has a past.
    started_from_cursor: bool,
    resume_session_at: Option<String>,
    /// The resumed transcript, read while the CLI starts when the host asked for it (`prefetch_history`). Taken by the first `read_thread` for
    /// the same session id; anything else reads afresh.
    history_prefetch: RefCell<Option<HistoryPrefetch>>,
    /// The CLI's own transcript, read for what stdout never says about a goal: met, impossible, cleared by an error, and what
    /// `--resume` re-arms.
    goal_transcript: Rc<ClaudeGoalTranscript>,
    /// Goal transcript work, one item at a time, never on the message loop. A new link is a new promise (`ptr_eq`).
    goal_work: RefCell<Promise<()>>,
    /// A throttled goal `progress`, flushed when its window ends.
    goal_flush_timer: RefCell<Option<Timer>>,
    /// False once `session.exited` is out: nothing may follow it.
    goal_output_open: Cell<bool>,
    /// The one teardown, once it has begun (see [`ClaudeSession::teardown`]).
    teardown_done: RefCell<Option<Promise<()>>>,
    /// A profile chat's launch files (secrets), removed by the teardown.
    profile_files: RefCell<Option<ClaudeProfileLaunchFiles>>,
    /// A transcript walk is under way; the ones asked for behind it wait in `transcript_walks_waiting`.
    transcript_walking: Cell<bool>,
    transcript_walks_waiting: RefCell<VecDeque<Rc<TranscriptWalk>>>,
    /// The pending verdict re-read, if any (`GOAL_VERDICT_REREAD_DELAYS_MS`).
    verdict_reread_timer: RefCell<Option<Timer>>,
    /// A per-task Stop (`stop_task`) reached a subagent in THIS CLI process, so the CLI holds its `stoppedByUser` mark in memory and would refuse
    /// to resume it until it restarts ([`ClaudeSession::wants_restart`]). A new session starts without it.
    subagent_stopped: Cell<bool>,
}

impl ClaudeSession {
    /// `new ClaudeSession(options)`: nothing is started. Reads the context's clock once.
    pub fn new(options: ClaudeSessionOptions) -> Rc<Self> {
        Rc::new_cyclic(|me: &Weak<Self>| {
            let stderr = StderrCapture::new(ClassifyOptions {
                home_dirs: if options.home.path.is_empty() { Vec::new() } else { vec![options.home.path.clone()] },
                ..Default::default()
            });
            let goal_transcript = Rc::new(ClaudeGoalTranscript::new(ClaudeGoalTranscriptOptions {
                config_dir: claude_config_dir(&options.env),
                cwd: options.cwd.clone(),
            }));
            let normalizer = ClaudeNormalizer::new(NormalizerOptions {
                on_raw_frame: Some({
                    let (context, thread_id) = (options.context.clone(), options.thread_id.clone());
                    Rc::new(move |frame| context.log_raw_frame(&thread_id, frame))
                }),
                on_background_shell: Some(calling(me, |session, change| session.on_background_shell(change))),
                on_workflow_agent: Some(calling(me, |session, change| session.on_workflow_agent(change))),
                on_usage_limits_stale: options.on_usage_limits_stale.clone(),
                known_goal: options.known_goal.clone(),
                on_goal_set_point: Some({
                    let call = calling(me, |session, ()| session.mark_goal_set_point());
                    Rc::new(move || call(()))
                }),
                on_goal_transcript_check: Some({
                    let call = calling(me, |session, ()| session.check_goal_transcript(GoalTranscriptCheck { at_turn_end: false, turn_id: None }));
                    Rc::new(move || call(()))
                }),
                on_goal_progress_deferred: Some(calling(me, |session, due_at_ms| session.schedule_goal_flush(due_at_ms))),
                ..NormalizerOptions::new(options.thread_id.clone(), options.context.clock.clone(), options.context.ids.clone())
            });
            normalizer.set_scoped_limit_names(options.scoped_limit_names.clone());
            let cursor = options.resume_cursor.as_ref();
            if let Some(ids) = cursor.and_then(|cursor| cursor.turn_start_message_ids.as_ref()) {
                normalizer.turn_start_message_ids.borrow_mut().extend(ids.iter().cloned());
            }
            normalizer.turn_boundaries.borrow_mut().extend(claude_turn_boundaries_from_cursor(cursor));
            let now = options.context.clock.now_iso();
            let record = ProviderSession {
                thread_id: options.thread_id.clone(),
                status: ProviderSessionStatus::Starting,
                runtime_mode: options.runtime_mode,
                cwd: Some(options.cwd.clone()),
                model: Some(options.model_selection.model.clone()).filter(|model| !model.is_empty()),
                resume_cursor: cursor.map(cursor_value),
                active_turn_id: None,
                created_at: now.clone(),
                updated_at: now,
                last_error: None,
            };
            Self {
                thread_id: options.thread_id.clone(),
                normalizer,
                me: me.clone(),
                prompt_queue: Rc::new(AsyncEventQueue::new(EventQueueOptions { max_buffered: usize::MAX, ..Default::default() })),
                pending_approvals: RefCell::default(),
                pending_user_inputs: RefCell::default(),
                stderr,
                query: RefCell::default(),
                leftovers: RefCell::default(),
                init_commands: RefCell::default(),
                record: RefCell::new(record),
                closed: Cell::new(false),
                session_tools_life: AbortController::new(),
                session_tool_names: RefCell::new(Rc::new(Rc::default)),
                context_usage_unavailable_logged: Cell::new(false),
                host_initiated_stop: Cell::new(false),
                stream_done: RefCell::default(),
                turn_settled: RefCell::default(),
                watchdog: RefCell::default(),
                background_shells: RefCell::default(),
                workflow_tails: RefCell::default(),
                workflow_tail_timer: RefCell::default(),
                workflow_tail_work: RefCell::new(Promise::resolved(())),
                last_activity_ms: Cell::new(0),
                has_open_tool: Cell::new(false),
                base_permission_mode: Cell::new(PermissionMode::Default),
                current_model: RefCell::default(),
                current_effort: Cell::new(None),
                resume_session_id: RefCell::new(cursor.map(|cursor| cursor.resume.clone())),
                started_from_cursor: cursor.is_some(),
                resume_session_at: cursor.and_then(|cursor| cursor.resume_session_at.clone()),
                history_prefetch: RefCell::default(),
                goal_transcript,
                goal_work: RefCell::new(Promise::resolved(())),
                goal_flush_timer: RefCell::default(),
                goal_output_open: Cell::new(true),
                teardown_done: RefCell::default(),
                profile_files: RefCell::default(),
                transcript_walking: Cell::new(false),
                transcript_walks_waiting: RefCell::default(),
                verdict_reread_timer: RefCell::default(),
                subagent_stopped: Cell::new(false),
                options,
            }
        })
    }

    /// The session as the host lists it.
    ///
    /// Its cursor is recomputed, not handed out as last recorded: Claude's session id moves whenever the SDK re-inits (a compaction forks it) and
    /// every turn adds a start message id, but nothing writes the record's cursor between `send_turn` calls. The host reads this on
    /// `turn.completed` to persist the new native boundary for a turn it did not dispatch itself: a background turn has no `send_turn` result at
    /// all (*T3: `ProviderService.ts:1104-1129`*).
    pub fn session(&self) -> ProviderSession {
        self.current_cursor();
        self.record.borrow().clone()
    }

    /// Whether the session is not closed (a teardown closes it at once).
    pub fn is_alive(&self) -> bool {
        !self.closed.get()
    }

    /// The running turn, a synthetic one included.
    pub fn active_turn_id(&self) -> Option<String> {
        self.normalizer.turn_state().map(|turn| turn.turn_id.clone())
    }

    /// The goal this session last reported: what the host's fold now holds,
    /// and so the `known_goal` a restart of this thread must compare against.
    pub fn tracked_goal(&self) -> Option<AgentGoal> {
        self.normalizer.goals.last_emitted()
    }

    /// Whether this session asks the host to restart its CLI, resuming the same conversation, at the next send: a per-task
    /// Stop reached a subagent, and nothing of this process runs any more (no turn, no live task), so a restart kills nothing. The restart clears
    /// the meta files' marks before the new CLI starts (`clear_stop_markers`). Never in a box: its CLI's meta files are the box's, which that
    /// clear does not reach, so a restart would not help.
    pub fn wants_restart(&self) -> bool {
        self.subagent_stopped.get()
            && !self.closed.get()
            && self.options.box_.is_none()
            && self.normalizer.turn_state().is_none()
            && self.normalizer.live_tasks().is_empty()
    }

    /// boxes: the box launch this session's CLI runs under; `None` on this machine.
    pub fn box_launch(&self) -> Option<Rc<BoxLaunch>> {
        self.options.box_.as_ref().map(|session| session.launch.clone())
    }

    /// The cursor a session started now would resume from, also written to the record. `None` before there is a native session id.
    pub fn current_cursor(&self) -> Option<ClaudeResumeCursor> {
        let session_id = self.normalizer.provider_session_id().or_else(|| self.resume_session_id.borrow().clone())?;
        self.resume_session_id.replace(Some(session_id.clone()));
        let cursor = build_claude_resume_cursor(BuildClaudeResumeCursorInput {
            thread_id: &self.thread_id,
            session_id: &session_id,
            resume_session_at: None,
            turn_start_message_ids: &self.normalizer.turn_start_message_ids.borrow(),
            turn_boundaries: Some(&self.normalizer.turn_boundaries.borrow()),
        });
        self.record.borrow_mut().resume_cursor = Some(cursor_value(&cursor));
        Some(cursor)
    }

    /// Change the record, stamped now.
    fn update_record(&self, change: impl FnOnce(&mut ProviderSession)) {
        let now = self.options.context.clock.now_iso();
        let mut record = self.record.borrow_mut();
        change(&mut record);
        record.updated_at = now;
    }

    /// The context's clock, epoch ms.
    fn now_ms(&self) -> i64 {
        self.options.context.clock.now().get_time() as i64
    }

    /// Hand a batch to the host; an empty one is nothing. A batch that left no turn settles whoever waits for the turn's end.
    fn emit(&self, events: Vec<RuntimeEvent>) {
        if events.is_empty() {
            return;
        }
        (self.options.emit)(events);
        if self.normalizer.turn_state().is_none() {
            let settled = self.turn_settled.borrow().clone();
            if let Some(settled) = settled {
                settled.resolve(());
            }
            self.record.borrow_mut().active_turn_id = None;
        }
    }
}

/// A normaliser callback that calls `f` on the session, or nothing once it is gone.
fn calling<A: 'static>(me: &Weak<ClaudeSession>, f: impl Fn(&Rc<ClaudeSession>, A) + 'static) -> Rc<dyn Fn(A)> {
    let me = me.clone();
    Rc::new(move |argument| {
        if let Some(session) = me.upgrade() {
            f(&session, argument);
        }
    })
}

/// A cursor as the contract's opaque value.
fn cursor_value(cursor: &ClaudeResumeCursor) -> Value {
    serde_json::to_value(cursor).unwrap_or(Value::Null)
}
