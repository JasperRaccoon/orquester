//! Port of apps/daemon/src/agent-host/orchestration/testing/scripted-adapter.ts
//!
//! Agent host: a scripted in-process adapter.
//!
//! Ported in spirit from T3 Code (MIT): `apps/server/integration/TestProviderAdapter.integration.ts`, a fake `ProviderAdapterShape` with scripted
//! per-turn events and an optional resume failure.
//!
//! It emits canned [`RuntimeEvent`]s and records every call, so the reconcile, the restart policy and every command can be asserted
//! without a provider, an account or a network. **Nothing here waits on a timer**: a test drives it by pushing events and awaiting the
//! orchestrator's drain.
use super::fakes::Override;
use async_trait::async_trait;
use indexmap::IndexMap;
use orq_agent_host_boxes_1::agent_host::adapter::{
    AdapterMcpApps, AdapterMethods, AgentAdapter, ApprovalResponseOptions, ForkConversationInput, ForkConversationResult, GoalCommandOptions,
    GoalCommandResult, HostGoalCommand, RecycleIdleServersResult, RefreshSnapshotInput, RollbackTarget, RuntimeEventStream, SendTurnInput,
    SendTurnResult, SessionCatalog, StartSessionInput, StopSessionOptions, UserInputResponseOptions,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AdapterCapabilities, AgentAdapterId, ApprovalDecision, ProviderAuth, ProviderAuthStatus, ProviderCompaction, ProviderSession, ProviderSessionStatus,
    ProviderSnapshot, ProviderSnapshotStatus, RuntimeEvent, SessionModelSwitch, ThreadSnapshot,
};
use rt::promise::after_microtasks;
use rt::{Deferred, Error, LocalBoxFuture, Promise, Result, json};
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;

rt::string_enum! {
    /// [`ScriptedCall::kind`]: the method called.
    pub enum ScriptedCallKind {
        StartSession = "startSession",
        SendTurn = "sendTurn",
        InterruptTurn = "interruptTurn",
        RespondToApproval = "respondToApproval",
        RespondToUserInput = "respondToUserInput",
        Compact = "compact",
        BackgroundTasks = "backgroundTasks",
        StopTask = "stopTask",
        GoalCommand = "goalCommand",
        ReadThread = "readThread",
        ProjectHistory = "projectHistory",
        RollbackThread = "rollbackThread",
        ForkConversation = "forkConversation",
        StopSession = "stopSession",
        PrepareUserEnd = "prepareUserEnd",
        SweepEndedSession = "sweepEndedSession",
        StopAll = "stopAll",
        RefreshSnapshot = "refreshSnapshot",
    }
}

/// One call the adapter took.
#[derive(Clone, Debug, PartialEq)]
pub struct ScriptedCall {
    pub kind: ScriptedCallKind,
    pub thread_id: Option<String>,
    /// The call's input as JSON (`startSession`'s is its `StartSessionInput`, `goalCommand`'s its command); `None` where TS records none.
    pub detail: Option<Value>,
}

rt::string_enum! {
    /// The call [`ScriptedAdapter::fail_next`] fails, by TS's option name.
    pub enum ScriptedFailure {
        StartSession = "failStartSession",
        SendTurn = "failSendTurn",
        Approval = "failApproval",
        StopTask = "failStopTask",
    }
}

/// [`ScriptedAdapterOptions::project_history`].
pub type ScriptedProjectHistory = Rc<dyn Fn(&ThreadSnapshot) -> Result<Vec<RuntimeEvent>>>;
/// [`ScriptedAdapterOptions::goal_command`].
pub type ScriptedGoalCommand = Rc<dyn Fn(&str, HostGoalCommand, GoalCommandOptions) -> LocalBoxFuture<'static, Result<GoalCommandResult>>>;
/// [`ScriptedAdapterOptions::fork_conversation`].
pub type ScriptedForkConversation = Rc<dyn Fn(ForkConversationInput) -> LocalBoxFuture<'static, Result<ForkConversationResult>>>;

/// [`create_scripted_adapter`]'s options.
#[derive(Clone, Default)]
pub struct ScriptedAdapterOptions {
    /// `None`: `claude`.
    pub id: Option<AgentAdapterId>,
    /// The `read_thread` result a resume replays. `None`: no turns.
    pub history: Option<ThreadSnapshot>,
    /// `None` models an adapter with no `project_history` at all.
    pub project_history: Option<ScriptedProjectHistory>,
    /// `None`: [`default_scripted_capabilities`]. TS merges a partial over those: write `AdapterCapabilities { …, ..default_scripted_capabilities() }`.
    pub capabilities: Option<AdapterCapabilities>,
    /// Fail the next `start_session` with this error, then clear it.
    pub fail_start_session: Option<Error>,
    pub fail_send_turn: Option<Error>,
    pub fail_approval: Option<Error>,
    pub fail_stop_task: Option<Error>,
    /// `None`: `9.9.9`.
    pub version: Option<String>,
    /// A host-parsed `/goal …`. `None` models an adapter with no `goal_command` at all: every provider but Codex. Every call is
    /// recorded, as `goalCommand` with the command as its detail, before this runs.
    pub goal_command: Option<ScriptedGoalCommand>,
    /// Thread lineage's native fork. `None` models an adapter with no fork of its own (Grok). Every call is recorded, as
    /// `forkConversation` with the input as its detail, before this runs.
    pub fork_conversation: Option<ScriptedForkConversation>,
}

/// What a scripted adapter can do unless its options say otherwise.
pub const fn default_scripted_capabilities() -> AdapterCapabilities {
    AdapterCapabilities::new(SessionModelSwitch::InSession, true, true, ProviderCompaction::Native)
}

/// The [`ScriptedAdapter`] methods a test may replace, or add: an optional method the adapter does not have by itself is there
/// ([`AgentAdapter::methods`]) once it is set.
#[derive(Default)]
pub struct ScriptedAdapterOverrides {
    pub start_session: Override<dyn Fn(StartSessionInput) -> Promise<Result<ProviderSession>>>,
    pub start_rewound_session: Override<dyn Fn(StartSessionInput, RollbackTarget) -> Promise<Result<ProviderSession>>>,
    pub send_turn: Override<dyn Fn(SendTurnInput) -> Promise<Result<SendTurnResult>>>,
    pub interrupt_turn: Override<dyn Fn(&str, Option<&str>) -> Promise<Result<()>>>,
    pub compact: Override<dyn Fn(&str) -> Promise<Result<()>>>,
    pub session_catalog: Override<dyn Fn(&str) -> Promise<Result<Option<SessionCatalog>>>>,
    pub read_thread: Override<dyn Fn(&str) -> Promise<Result<ThreadSnapshot>>>,
    pub rollback_thread: Override<dyn Fn(&str, i64, Option<RollbackTarget>) -> Promise<Result<Option<ProviderSession>>>>,
    pub background_task_live: Override<dyn Fn(&str, &str) -> Option<bool>>,
    pub wants_session_restart: Override<dyn Fn(&str) -> bool>,
    pub respond_to_user_input: Override<dyn Fn(&str, &str) -> Promise<Result<()>>>,
    pub stop_session: Override<dyn Fn(&str, StopSessionOptions) -> Promise<Result<()>>>,
    pub recycle_idle_servers: Override<dyn Fn(Option<&str>) -> Promise<Result<RecycleIdleServersResult>>>,
    pub mcp_apps: Override<dyn AdapterMcpApps>,
    /// Another event stream in place of the adapter's own.
    pub events: Override<dyn RuntimeEventStream>,
}

/// A tiny unbounded async queue: `emit` never blocks, `close` ends the stream after what it holds.
#[derive(Default)]
struct ScriptedEvents {
    buffer: RefCell<VecDeque<RuntimeEvent>>,
    waiting: RefCell<Option<Deferred<()>>>,
    closed: Cell<bool>,
}
impl ScriptedEvents {
    fn wake(&self) {
        if let Some(waiting) = self.waiting.take() {
            waiting.resolve(());
        }
    }
}
#[async_trait(?Send)]
impl RuntimeEventStream for ScriptedEvents {
    async fn next(&self) -> Result<Option<RuntimeEvent>> {
        loop {
            let queued = self.buffer.borrow_mut().pop_front();
            if queued.is_some() || self.closed.get() {
                return Ok(queued);
            }
            let waiting = self.waiting.borrow_mut().get_or_insert_with(Deferred::new).promise();
            waiting.await;
        }
    }
}

/// What an adapter and its [`ScriptedAdapter::original`] share beside the records.
struct Scripted {
    id: AgentAdapterId,
    capabilities: Rc<AdapterCapabilities>,
    options: ScriptedAdapterOptions,
    sessions: RefCell<IndexMap<String, ProviderSession>>,
    turn_counter: Cell<i64>,
    last_start: RefCell<Option<StartSessionInput>>,
    last_turn: RefCell<Option<SendTurnInput>>,
    failures: RefCell<IndexMap<ScriptedFailure, Error>>,
    events: Rc<ScriptedEvents>,
}

/// The scripted adapter, used as `Rc<ScriptedAdapter>`. No borrow of its records outlives a call.
pub struct ScriptedAdapter {
    pub calls: Rc<RefCell<Vec<ScriptedCall>>>,
    /// Turn ids handed out by `send_turn`, in order.
    pub turn_ids: Rc<RefCell<Vec<String>>>,
    /// The options every `goal_command` call was handed, in call order.
    pub goal_command_options: Rc<RefCell<Vec<GoalCommandOptions>>>,
    pub overrides: ScriptedAdapterOverrides,
    scripted: Rc<Scripted>,
}

/// `new Date(0).toISOString()`.
const EPOCH_ISO: &str = "1970-01-01T00:00:00.000Z";

/// A call of a method this adapter does not have.
fn absent(name: &str) -> Error {
    Error::type_error(format!("adapter.{name} is not a function"))
}

impl ScriptedAdapter {
    /// Push one runtime event onto the adapter's stream. Never blocks.
    pub fn emit(&self, event: RuntimeEvent) {
        self.scripted.events.buffer.borrow_mut().push_back(event);
        self.scripted.events.wake();
    }
    /// End the stream, so the host's `consume()` returns.
    pub fn close(&self) {
        self.scripted.events.closed.set(true);
        self.scripted.events.wake();
    }
    /// Make the next call of that kind fail.
    pub fn fail_next(&self, kind: ScriptedFailure, error: Error) {
        self.scripted.failures.borrow_mut().insert(kind, error);
    }
    /// The last `start_session` input, for restart assertions.
    pub fn last_start(&self) -> Option<StartSessionInput> {
        self.scripted.last_start.borrow().clone()
    }
    /// The last `send_turn` input.
    pub fn last_turn(&self) -> Option<SendTurnInput> {
        self.scripted.last_turn.borrow().clone()
    }
    /// The same adapter without this one's overrides: what a replacement calls to reach the replaced method, and, with an override set on the answer,
    /// TS's `{ ...adapter, events }`. It shares every record, session and the stream.
    pub fn original(&self) -> Rc<ScriptedAdapter> {
        Rc::new(Self {
            calls: self.calls.clone(),
            turn_ids: self.turn_ids.clone(),
            goal_command_options: self.goal_command_options.clone(),
            overrides: ScriptedAdapterOverrides::default(),
            scripted: self.scripted.clone(),
        })
    }
    fn record(&self, kind: ScriptedCallKind, thread_id: Option<&str>, detail: Option<Value>) {
        self.calls.borrow_mut().push(ScriptedCall { kind, thread_id: thread_id.map(str::to_owned), detail });
    }
    /// The failure planted for a call of that kind, once.
    fn take(&self, kind: ScriptedFailure) -> Result<()> {
        self.scripted.failures.borrow_mut().shift_remove(&kind).map_or(Ok(()), Err)
    }
    fn snapshot(&self, checked_at: &str) -> ProviderSnapshot {
        let id = self.scripted.id;
        ProviderSnapshot {
            id,
            ref_ids: vec![id.as_str().to_owned()],
            installed: false,
            version: None,
            status: ProviderSnapshotStatus::Unknown,
            message: Some(format!("{} provider status has not been checked in this session yet.", id.as_str())),
            auth: ProviderAuth::new(ProviderAuthStatus::Unknown),
            checked_at: checked_at.to_owned(),
            models: vec![],
            slash_commands: vec![],
            command_catalog_note: None,
            skills: vec![],
            workspace_snapshots: None,
            usage_limits: None,
            version_advisory: None,
            capabilities: (*self.scripted.capabilities).clone(),
            origin: rt::Origin::new(),
        }
    }
}

impl AgentAdapter for ScriptedAdapter {
    fn id(&self) -> AgentAdapterId {
        self.scripted.id
    }
    fn capabilities(&self) -> Rc<AdapterCapabilities> {
        self.scripted.capabilities.clone()
    }
    fn methods(&self) -> AdapterMethods {
        AdapterMethods {
            start_rewound_session: self.overrides.start_rewound_session.get().is_some(),
            background_tasks: true,
            stop_task: true,
            session_catalog: self.overrides.session_catalog.get().is_some(),
            goal_command: self.scripted.options.goal_command.is_some(),
            project_history: self.scripted.options.project_history.is_some(),
            fork_conversation: self.scripted.options.fork_conversation.is_some(),
            prepare_user_end: true,
            sweep_ended_session: true,
            recycle_idle_servers: self.overrides.recycle_idle_servers.get().is_some(),
        }
    }
    fn start_session(&self, input: StartSessionInput) -> Promise<Result<ProviderSession>> {
        if let Some(start_session) = self.overrides.start_session.get() {
            return start_session(input);
        }
        self.record(ScriptedCallKind::StartSession, Some(&input.thread_id), Some(json::to_value(&input)));
        *self.scripted.last_start.borrow_mut() = Some(input.clone());
        if let Err(failure) = self.take(ScriptedFailure::StartSession) {
            return Promise::resolved(Err(failure));
        }
        let session = ProviderSession {
            thread_id: input.thread_id.clone(),
            status: ProviderSessionStatus::Ready,
            runtime_mode: input.runtime_mode,
            cwd: Some(input.cwd),
            model: Some(input.model_selection.model),
            resume_cursor: input.resume_cursor,
            active_turn_id: None,
            created_at: EPOCH_ISO.to_owned(),
            updated_at: EPOCH_ISO.to_owned(),
            last_error: None,
        };
        self.scripted.sessions.borrow_mut().insert(input.thread_id, session.clone());
        Promise::resolved(Ok(session))
    }
    fn start_rewound_session(&self, input: StartSessionInput, target: RollbackTarget) -> Promise<Result<ProviderSession>> {
        match self.overrides.start_rewound_session.get() {
            Some(start_rewound_session) => start_rewound_session(input, target),
            None => Promise::resolved(Err(absent("startRewoundSession"))),
        }
    }
    fn send_turn(&self, input: SendTurnInput) -> Promise<Result<SendTurnResult>> {
        if let Some(send_turn) = self.overrides.send_turn.get() {
            return send_turn(input);
        }
        self.record(ScriptedCallKind::SendTurn, Some(&input.thread_id), Some(json::to_value(&input)));
        *self.scripted.last_turn.borrow_mut() = Some(input.clone());
        if let Err(failure) = self.take(ScriptedFailure::SendTurn) {
            return Promise::resolved(Err(failure));
        }
        self.scripted.turn_counter.set(self.scripted.turn_counter.get() + 1);
        let turn_id = format!("turn-{}", self.scripted.turn_counter.get());
        self.turn_ids.borrow_mut().push(turn_id.clone());
        if let Some(session) = self.scripted.sessions.borrow_mut().get_mut(&input.thread_id) {
            session.status = ProviderSessionStatus::Running;
            session.active_turn_id = Some(turn_id.clone());
        }
        let resume_cursor = Some(json!({ "cursor": turn_id }));
        Promise::resolved(Ok(SendTurnResult { turn_id, resume_cursor }))
    }
    fn interrupt_turn(&self, thread_id: &str, turn_id: Option<&str>) -> Promise<Result<()>> {
        if let Some(interrupt_turn) = self.overrides.interrupt_turn.get() {
            return interrupt_turn(thread_id, turn_id);
        }
        self.record(ScriptedCallKind::InterruptTurn, Some(thread_id), Some(json!(turn_id)));
        Promise::resolved(Ok(()))
    }
    fn respond_to_approval(&self, thread_id: &str, request_id: &str, decision: ApprovalDecision, options: ApprovalResponseOptions) -> Promise<Result<()>> {
        let mut detail = json!({ "requestId": request_id, "decision": decision });
        if options.redirect == Some(true) {
            detail["redirect"] = json!(true);
        }
        if let Some(feedback) = options.feedback {
            detail["feedback"] = json!(feedback);
        }
        self.record(ScriptedCallKind::RespondToApproval, Some(thread_id), Some(detail));
        Promise::resolved(self.take(ScriptedFailure::Approval))
    }
    fn respond_to_user_input(&self, thread_id: &str, request_id: &str, answers: Map<String, Value>, options: UserInputResponseOptions) -> Promise<Result<()>> {
        let mut detail = json!({ "requestId": request_id, "answers": answers });
        if options.cancel == Some(true) {
            detail["cancel"] = json!(true);
        }
        self.record(ScriptedCallKind::RespondToUserInput, Some(thread_id), Some(detail));
        match self.overrides.respond_to_user_input.get() {
            Some(respond) => respond(thread_id, request_id),
            None => Promise::resolved(Ok(())),
        }
    }
    fn compact(&self, thread_id: &str) -> Promise<Result<()>> {
        if let Some(compact) = self.overrides.compact.get() {
            return compact(thread_id);
        }
        self.record(ScriptedCallKind::Compact, Some(thread_id), None);
        Promise::resolved(Ok(()))
    }
    fn background_tasks(&self, thread_id: &str, tool_use_id: Option<&str>) -> Promise<Result<bool>> {
        let detail = tool_use_id.map_or_else(|| json!({}), |tool_use_id| json!({ "toolUseId": tool_use_id }));
        self.record(ScriptedCallKind::BackgroundTasks, Some(thread_id), Some(detail));
        Promise::resolved(Ok(true))
    }
    fn stop_task(&self, thread_id: &str, task_id: &str) -> Promise<Result<()>> {
        self.record(ScriptedCallKind::StopTask, Some(thread_id), Some(json!({ "taskId": task_id })));
        Promise::resolved(self.take(ScriptedFailure::StopTask))
    }
    fn session_catalog(&self, thread_id: &str) -> Promise<Result<Option<SessionCatalog>>> {
        match self.overrides.session_catalog.get() {
            Some(session_catalog) => session_catalog(thread_id),
            None => Promise::resolved(Err(absent("sessionCatalog"))),
        }
    }
    fn goal_command(&self, thread_id: &str, command: HostGoalCommand, options: GoalCommandOptions) -> Promise<Result<GoalCommandResult>> {
        let Some(goal_command) = &self.scripted.options.goal_command else { return Promise::resolved(Err(absent("goalCommand"))) };
        self.record(ScriptedCallKind::GoalCommand, Some(thread_id), Some(json::to_value(&command)));
        self.goal_command_options.borrow_mut().push(options.clone());
        rt::spawn(goal_command(thread_id, command, options))
    }
    fn read_thread(&self, thread_id: &str) -> Promise<Result<ThreadSnapshot>> {
        if let Some(read_thread) = self.overrides.read_thread.get() {
            return read_thread(thread_id);
        }
        self.record(ScriptedCallKind::ReadThread, Some(thread_id), None);
        let history = self.scripted.options.history.clone();
        Promise::resolved(Ok(history.unwrap_or_else(|| ThreadSnapshot { thread_id: thread_id.to_owned(), turns: vec![] })))
    }
    fn project_history(&self, snapshot: &ThreadSnapshot) -> Result<Vec<RuntimeEvent>> {
        let Some(project_history) = &self.scripted.options.project_history else { return Err(absent("projectHistory")) };
        self.record(ScriptedCallKind::ProjectHistory, None, Some(json::to_value(snapshot)));
        project_history(snapshot)
    }
    fn rollback_thread(&self, thread_id: &str, num_turns: i64, target: Option<RollbackTarget>) -> Promise<Result<Option<ProviderSession>>> {
        if let Some(rollback_thread) = self.overrides.rollback_thread.get() {
            return rollback_thread(thread_id, num_turns, target);
        }
        // `target` is the cut by turn id: recorded whole, because naming the right turns is the whole point of it.
        let mut detail = json!({ "numTurns": num_turns });
        if let Some(target) = target {
            detail["target"] = json::to_value(&target);
        }
        self.record(ScriptedCallKind::RollbackThread, Some(thread_id), Some(detail));
        Promise::resolved(Ok(None))
    }
    fn fork_conversation(&self, input: ForkConversationInput) -> Promise<Result<ForkConversationResult>> {
        let Some(fork_conversation) = &self.scripted.options.fork_conversation else { return Promise::resolved(Err(absent("forkConversation"))) };
        self.record(ScriptedCallKind::ForkConversation, Some(&input.thread_id), Some(json::to_value(&input)));
        rt::spawn(fork_conversation(input))
    }
    fn list_sessions(&self) -> Vec<ProviderSession> {
        self.scripted.sessions.borrow().values().cloned().collect()
    }
    fn has_session(&self, thread_id: &str) -> bool {
        self.scripted.sessions.borrow().contains_key(thread_id)
    }
    fn background_task_live(&self, thread_id: &str, task_id: &str) -> Option<bool> {
        self.overrides.background_task_live.get()?(thread_id, task_id)
    }
    fn wants_session_restart(&self, thread_id: &str) -> bool {
        self.overrides.wants_session_restart.get().is_some_and(|wants_session_restart| wants_session_restart(thread_id))
    }
    fn stop_session(&self, thread_id: &str, options: StopSessionOptions) -> Promise<Result<()>> {
        if let Some(stop_session) = self.overrides.stop_session.get() {
            return stop_session(thread_id, options);
        }
        let detail = (options.ended_by_user == Some(true)).then(|| json!({ "endedByUser": true }));
        self.record(ScriptedCallKind::StopSession, Some(thread_id), detail);
        self.scripted.sessions.borrow_mut().shift_remove(thread_id);
        Promise::resolved(Ok(()))
    }
    fn prepare_user_end(&self, thread_id: &str) -> Promise<Result<()>> {
        self.record(ScriptedCallKind::PrepareUserEnd, Some(thread_id), None);
        rt::spawn(async {
            after_microtasks(1).await;
            Ok(())
        })
    }
    fn sweep_ended_session(&self, thread_id: &str) -> Promise<Result<()>> {
        self.record(ScriptedCallKind::SweepEndedSession, Some(thread_id), None);
        rt::spawn(async {
            after_microtasks(1).await;
            Ok(())
        })
    }
    fn recycle_idle_servers(&self, pool_key: Option<&str>) -> Promise<Result<RecycleIdleServersResult>> {
        match self.overrides.recycle_idle_servers.get() {
            Some(recycle_idle_servers) => recycle_idle_servers(pool_key),
            None => Promise::resolved(Err(absent("recycleIdleServers"))),
        }
    }
    fn stop_all(&self) -> Promise<Result<()>> {
        self.record(ScriptedCallKind::StopAll, None, None);
        self.scripted.sessions.borrow_mut().clear();
        Promise::resolved(Ok(()))
    }
    fn refresh_snapshot(&self, input: RefreshSnapshotInput) -> Promise<Result<ProviderSnapshot>> {
        let mut detail = Map::new();
        if let Some(cwd) = input.cwd {
            detail.insert("cwd".to_owned(), Value::String(cwd));
        }
        if let Some(home) = &input.home {
            detail.insert("home".to_owned(), json::to_value(home));
        }
        if let Some(background) = &input.background {
            detail.insert("background".to_owned(), json::to_value(background));
        }
        self.record(ScriptedCallKind::RefreshSnapshot, None, (!detail.is_empty()).then_some(Value::Object(detail)));
        Promise::resolved(Ok(ProviderSnapshot {
            installed: true,
            version: Some(self.scripted.options.version.clone().unwrap_or_else(|| "9.9.9".to_owned())),
            status: ProviderSnapshotStatus::Ready,
            message: None,
            auth: ProviderAuth::new(ProviderAuthStatus::Authenticated),
            ..self.snapshot(EPOCH_ISO)
        }))
    }
    /// Layer one: the synchronous, never-`error` pending seed.
    fn pending_snapshot(&self, checked_at: &str) -> ProviderSnapshot {
        self.snapshot(checked_at)
    }
    fn mcp_apps(&self) -> Option<Rc<dyn AdapterMcpApps>> {
        self.overrides.mcp_apps.get()
    }
    fn events(&self) -> Rc<dyn RuntimeEventStream> {
        self.overrides.events.get().unwrap_or_else(|| self.scripted.events.clone())
    }
}

/// A scripted adapter.
pub fn create_scripted_adapter(mut options: ScriptedAdapterOptions) -> Rc<ScriptedAdapter> {
    let failures = [
        (ScriptedFailure::StartSession, options.fail_start_session.take()),
        (ScriptedFailure::SendTurn, options.fail_send_turn.take()),
        (ScriptedFailure::Approval, options.fail_approval.take()),
        (ScriptedFailure::StopTask, options.fail_stop_task.take()),
    ];
    Rc::new(ScriptedAdapter {
        calls: Rc::default(),
        turn_ids: Rc::default(),
        goal_command_options: Rc::default(),
        overrides: ScriptedAdapterOverrides::default(),
        scripted: Rc::new(Scripted {
            id: options.id.unwrap_or(AgentAdapterId::Claude),
            capabilities: Rc::new(options.capabilities.take().unwrap_or_else(default_scripted_capabilities)),
            options,
            sessions: RefCell::default(),
            turn_counter: Cell::new(0),
            last_start: RefCell::default(),
            last_turn: RefCell::default(),
            failures: RefCell::new(failures.into_iter().filter_map(|(kind, error)| Some((kind, error?))).collect()),
            events: Rc::default(),
        }),
    })
}
