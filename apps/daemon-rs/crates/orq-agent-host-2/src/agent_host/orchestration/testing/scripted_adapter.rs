//! Port of apps/daemon/src/agent-host/orchestration/testing/scripted-adapter.ts
//!
//! Agent host: a scripted in-process adapter (spec §9).
//!
//! Ported in spirit from T3 Code (MIT): `apps/server/integration/TestProviderAdapter.integration.ts`, a fake `ProviderAdapterShape` with scripted
//! per-turn events and an optional resume failure.
//!
//! It emits canned [`RuntimeEvent`]s and records every call, so the §3.3 reconcile, the §3.4 restart policy and every §6.2 command can be asserted
//! without a provider, an account or a network. **Nothing here waits on a timer**: a test drives it by pushing events and awaiting the
//! orchestrator's drain (§9).
use super::fakes::Override;
use orq_agent_host_boxes_1::agent_host::adapter::{
    AdapterMcpApps, AdapterMethods, AgentAdapter, ApprovalResponseOptions, ForkConversationInput, ForkConversationResult, GoalCommandOptions,
    GoalCommandResult, HostGoalCommand, RecycleIdleServersResult, RefreshSnapshotInput, RollbackTarget, RuntimeEventStream, SendTurnInput,
    SendTurnResult, SessionCatalog, StartSessionInput, StopSessionOptions, UserInputResponseOptions,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AdapterCapabilities, AgentAdapterId, ApprovalDecision, ProviderCompaction, ProviderSession, ProviderSnapshot, RuntimeEvent, SessionModelSwitch,
    ThreadSnapshot,
};
use rt::{Error, LocalBoxFuture, Promise, Result};
use serde_json::{Map, Value};
use std::cell::RefCell;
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
    /// The `read_thread` result a resume replays (E6). `None`: no turns.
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
    /// A host-parsed `/goal …` (goals §4.6). `None` models an adapter with no `goal_command` at all: every provider but Codex. Every call is
    /// recorded, as `goalCommand` with the command as its detail, before this runs.
    pub goal_command: Option<ScriptedGoalCommand>,
    /// Thread lineage's native fork (spec 2026-10-14 §6). `None` models an adapter with no fork of its own (Grok). Every call is recorded, as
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
    pub compact: Override<dyn Fn(&str) -> Promise<Result<()>>>,
    pub session_catalog: Override<dyn Fn(&str) -> Promise<Result<Option<SessionCatalog>>>>,
    pub read_thread: Override<dyn Fn(&str) -> Promise<Result<ThreadSnapshot>>>,
    pub rollback_thread: Override<dyn Fn(&str, i64, Option<RollbackTarget>) -> Promise<Result<Option<ProviderSession>>>>,
    pub background_task_live: Override<dyn Fn(&str, &str) -> Option<bool>>,
    pub wants_session_restart: Override<dyn Fn(&str) -> bool>,
    pub stop_session: Override<dyn Fn(&str, StopSessionOptions) -> Promise<Result<()>>>,
    pub recycle_idle_servers: Override<dyn Fn(Option<&str>) -> Promise<Result<RecycleIdleServersResult>>>,
    pub mcp_apps: Override<dyn AdapterMcpApps>,
    /// Another event stream in place of the adapter's own.
    pub events: Override<dyn RuntimeEventStream>,
}

/// The scripted adapter, used as `Rc<ScriptedAdapter>`. No borrow of its records outlives a call.
pub struct ScriptedAdapter {
    pub calls: Rc<RefCell<Vec<ScriptedCall>>>,
    /// Turn ids handed out by `send_turn`, in order.
    pub turn_ids: Rc<RefCell<Vec<String>>>,
    /// The options every `goal_command` call was handed, in call order.
    pub goal_command_options: Rc<RefCell<Vec<GoalCommandOptions>>>,
    pub overrides: ScriptedAdapterOverrides,
}

impl ScriptedAdapter {
    /// Push one runtime event onto the adapter's stream. Never blocks.
    pub fn emit(&self, _event: RuntimeEvent) {
        todo!()
    }
    /// End the stream, so the host's `consume()` returns.
    pub fn close(&self) {
        todo!()
    }
    /// Make the next call of that kind fail.
    pub fn fail_next(&self, _kind: ScriptedFailure, _error: Error) {
        todo!()
    }
    /// The last `start_session` input, for restart assertions.
    pub fn last_start(&self) -> Option<StartSessionInput> {
        todo!()
    }
    /// The last `send_turn` input.
    pub fn last_turn(&self) -> Option<SendTurnInput> {
        todo!()
    }
    /// The same adapter without this one's overrides: what a replacement calls to reach the replaced method, and, with an override set on the answer,
    /// TS's `{ ...adapter, events }`. It shares every record, session and the stream.
    pub fn original(&self) -> Rc<ScriptedAdapter> {
        todo!()
    }
}

impl AgentAdapter for ScriptedAdapter {
    fn id(&self) -> AgentAdapterId {
        todo!()
    }
    fn capabilities(&self) -> Rc<AdapterCapabilities> {
        todo!()
    }
    fn methods(&self) -> AdapterMethods {
        todo!()
    }
    fn start_session(&self, _input: StartSessionInput) -> Promise<Result<ProviderSession>> {
        todo!()
    }
    fn start_rewound_session(&self, _input: StartSessionInput, _target: RollbackTarget) -> Promise<Result<ProviderSession>> {
        todo!()
    }
    fn send_turn(&self, _input: SendTurnInput) -> Promise<Result<SendTurnResult>> {
        todo!()
    }
    fn interrupt_turn(&self, _thread_id: &str, _turn_id: Option<&str>) -> Promise<Result<()>> {
        todo!()
    }
    fn respond_to_approval(&self, _thread_id: &str, _request_id: &str, _decision: ApprovalDecision, _options: ApprovalResponseOptions) -> Promise<Result<()>> {
        todo!()
    }
    fn respond_to_user_input(&self, _thread_id: &str, _request_id: &str, _answers: Map<String, Value>, _options: UserInputResponseOptions) -> Promise<Result<()>> {
        todo!()
    }
    fn compact(&self, _thread_id: &str) -> Promise<Result<()>> {
        todo!()
    }
    fn background_tasks(&self, _thread_id: &str, _tool_use_id: Option<&str>) -> Promise<Result<bool>> {
        todo!()
    }
    fn stop_task(&self, _thread_id: &str, _task_id: &str) -> Promise<Result<()>> {
        todo!()
    }
    fn session_catalog(&self, _thread_id: &str) -> Promise<Result<Option<SessionCatalog>>> {
        todo!()
    }
    fn goal_command(&self, _thread_id: &str, _command: HostGoalCommand, _options: GoalCommandOptions) -> Promise<Result<GoalCommandResult>> {
        todo!()
    }
    fn read_thread(&self, _thread_id: &str) -> Promise<Result<ThreadSnapshot>> {
        todo!()
    }
    fn project_history(&self, _snapshot: &ThreadSnapshot) -> Result<Vec<RuntimeEvent>> {
        todo!()
    }
    fn rollback_thread(&self, _thread_id: &str, _num_turns: i64, _target: Option<RollbackTarget>) -> Promise<Result<Option<ProviderSession>>> {
        todo!()
    }
    fn fork_conversation(&self, _input: ForkConversationInput) -> Promise<Result<ForkConversationResult>> {
        todo!()
    }
    fn list_sessions(&self) -> Vec<ProviderSession> {
        todo!()
    }
    fn has_session(&self, _thread_id: &str) -> bool {
        todo!()
    }
    fn background_task_live(&self, _thread_id: &str, _task_id: &str) -> Option<bool> {
        todo!()
    }
    fn wants_session_restart(&self, _thread_id: &str) -> bool {
        todo!()
    }
    fn stop_session(&self, _thread_id: &str, _options: StopSessionOptions) -> Promise<Result<()>> {
        todo!()
    }
    fn prepare_user_end(&self, _thread_id: &str) -> Promise<Result<()>> {
        todo!()
    }
    fn sweep_ended_session(&self, _thread_id: &str) -> Promise<Result<()>> {
        todo!()
    }
    fn recycle_idle_servers(&self, _pool_key: Option<&str>) -> Promise<Result<RecycleIdleServersResult>> {
        todo!()
    }
    fn stop_all(&self) -> Promise<Result<()>> {
        todo!()
    }
    fn refresh_snapshot(&self, _input: RefreshSnapshotInput) -> Promise<Result<ProviderSnapshot>> {
        todo!()
    }
    fn pending_snapshot(&self, _checked_at: &str) -> ProviderSnapshot {
        todo!()
    }
    fn mcp_apps(&self) -> Option<Rc<dyn AdapterMcpApps>> {
        self.overrides.mcp_apps.get()
    }
    fn events(&self) -> Rc<dyn RuntimeEventStream> {
        todo!()
    }
}

/// A scripted adapter.
pub fn create_scripted_adapter(_options: ScriptedAdapterOptions) -> Rc<ScriptedAdapter> {
    todo!()
}
