//! Port of apps/daemon/src/agent-host/adapters/codex/index.ts
//!
//! Agent host: the Codex adapter (spec §4, §4.5 Codex).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/{CodexAdapter,CodexSessionRuntime,CodexProvider}.ts`,
//! `packages/effect-codex-app-server/src/{protocol,client}.ts`.
//!
//! One `codex app-server` child per thread, speaking hand-written NDJSON JSON-RPC over stdio (`protocol.rs`) typed by the bindings generated from
//! the installed CLI (`generated/`). Everything protocol-shaped lives in the sibling modules (`orq-adapter-codex-1` … `-5`,
//! `orq-adapter-opencode-1`); this file is the [`AgentAdapter`] surface and the per-thread bookkeeping around it.
pub mod box_launch;
pub mod context_windows;
pub mod event_queue;
pub mod fork;

/// §3.2 layer one: the pending seed the snapshot registry reads at construction.
pub use orq_adapter_opencode_1::agent_host::adapters::codex::probe::pending_codex_snapshot;

use self::context_windows::CodexContextWindows;
use self::event_queue::{AsyncEventQueue, EventQueueOptions};
use indexmap::IndexMap;
use orq_adapter_codex_5::agent_host::adapters::codex::session::CodexSession;
use orq_adapter_opencode_1::agent_host::adapters::codex::capabilities::CODEX_ADAPTER_CAPABILITIES;
use orq_adapters_1::agent_host::adapters::mcp_app_capture::McpAppSnapshotStore;
use orq_agent_host_boxes_1::agent_host::adapter::{
    AdapterContext, AdapterMcpApps, AdapterMcpTool, AdapterMethods, AgentAdapter, ApprovalResponseOptions, ForkConversationInput,
    ForkConversationResult, GoalCommandOptions, GoalCommandResult, HostGoalCommand, McpAppCallToolInput, McpAppModelContext,
    McpAppReadResourceInput, McpAppResourceContents, RefreshSnapshotInput, RollbackTarget, RuntimeEventStream, SendTurnInput, SendTurnResult,
    SessionCatalog, StartSessionInput, StopSessionOptions, UserInputResponseOptions,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AdapterCapabilities, AgentAdapterId, ApprovalDecision, McpAppCallToolResult, ProviderSession, ProviderSnapshot, RuntimeEvent, ThreadSnapshot,
};
use rt::{Promise, Result};
use serde_json::{Map, Value, json};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// The registry id whose resolved bin this adapter launches.
const CODEX_REF_ID: &str = "codex";
/// Provider snapshots are re-probed in the background on this cadence (§3.2).
const SNAPSHOT_TTL_MS: i64 = 5 * 60_000;
/// The apps whose model context one thread keeps for its next turn.
const MAX_APP_CONTEXTS_PER_THREAD: usize = 16;
/// §4.6.4: at most this many cwds per provider, oldest evicted. *T3: `apps/server/src/provider/Layers/ProviderRegistry.ts:80-100`.*
const MAX_WORKSPACE_SNAPSHOTS: usize = 16;

/// The adapter. Private: the host and the tests know it as an [`AgentAdapter`]. No borrow of a field is held while a session, the queue or the
/// context is called.
struct CodexAdapter {
    me: Weak<CodexAdapter>,
    context: AdapterContext,
    events: Rc<AsyncEventQueue<RuntimeEvent>>,
    /// By thread id.
    sessions: RefCell<IndexMap<String, Rc<CodexSession>>>,
    /// Every session stop in flight (a restart's, a replaced session's, the host's teardown's), so `stop_all` waits for all of them. The host's
    /// teardown calls it twice: the abort listener takes the session map and starts every stop, and `main.rs`'s own call, right after, finds the
    /// map empty; ending the event stream then would drop every row those stops still write.
    stopping: RefCell<IndexMap<u64, Promise<()>>>,
    stop_seq: Cell<u64>,
    cached_snapshot: RefCell<Option<ProviderSnapshot>>,
    cached_snapshot_at: Cell<i64>,
    /// Keyed by probe key, so probes for different cwds do not share a result.
    in_flight_snapshots: RefCell<IndexMap<String, Promise<Result<ProviderSnapshot>>>>,
    /// The cwds the cached snapshot overlays, oldest first.
    probed_cwds: RefCell<Vec<String>>,
    /// Each model's context windows, off the last catalogue that could be read (`context_windows.rs`).
    context_windows: RefCell<Rc<CodexContextWindows>>,
    /// MCP Apps' model context (spec 2026-10-14 §3), per thread and app, in this host's memory: what each app last told the agent, sent with
    /// every turn of the thread (Codex resends an entry only when it changed). A revert drops the thread's: the app it came from may be gone with
    /// the turns. A host restart forgets it; an app sends it again when it next updates.
    app_contexts: RefCell<IndexMap<String, IndexMap<String, String>>>,
    /// Every session's stored app snapshots, so an unchanged document is stored once per thread.
    mcp_app_snapshots: Rc<McpAppSnapshotStore>,
}

/// The Codex adapter over `context`, an `AdapterFactory`. Starts nothing and never fails; a host abort stops every session.
pub async fn create_codex_adapter(context: AdapterContext) -> Result<Rc<dyn AgentAdapter>> {
    let logger = context.logger.clone();
    let events = Rc::new(AsyncEventQueue::new(EventQueueOptions::on_drop(move |dropped| {
        logger.warn("codex: dropped runtime events under backpressure", Some(json!({ "dropped": dropped }).into()));
    })));
    let adapter = Rc::new_cyclic(|me: &Weak<CodexAdapter>| CodexAdapter {
        me: me.clone(),
        context,
        events,
        sessions: RefCell::default(),
        stopping: RefCell::default(),
        stop_seq: Cell::default(),
        cached_snapshot: RefCell::default(),
        cached_snapshot_at: Cell::default(),
        in_flight_snapshots: RefCell::default(),
        probed_cwds: RefCell::default(),
        context_windows: RefCell::default(),
        app_contexts: RefCell::default(),
        mcp_app_snapshots: Rc::new(McpAppSnapshotStore::new()),
    });
    // Honour host shutdown: every child is owned by its session's scope, and stopping the host closes every scope (§3.1).
    let me = adapter.me.clone();
    adapter.context.signal.on_abort(move |_| {
        if let Some(adapter) = me.upgrade() {
            adapter.stop_all().detach();
        }
    });
    Ok(adapter)
}

impl AgentAdapter for CodexAdapter {
    fn id(&self) -> AgentAdapterId {
        AgentAdapterId::Codex
    }
    fn capabilities(&self) -> Rc<AdapterCapabilities> {
        Rc::new(CODEX_ADAPTER_CAPABILITIES)
    }
    fn methods(&self) -> AdapterMethods {
        AdapterMethods { session_catalog: true, goal_command: true, project_history: true, fork_conversation: true, ..Default::default() }
    }

    fn start_session(&self, input: StartSessionInput) -> Promise<Result<ProviderSession>> {
        todo!()
    }
    fn send_turn(&self, input: SendTurnInput) -> Promise<Result<SendTurnResult>> {
        todo!()
    }
    /// The user's Stop (and the host's watchdog): an active goal is paused first, or Codex starts its next continuation the moment this turn
    /// settles (goals §6.2.4).
    fn interrupt_turn(&self, thread_id: &str, turn_id: Option<&str>) -> Promise<Result<()>> {
        todo!()
    }
    /// A redirect declines as any decline does (`decline`, so the turn goes on): the approval reply takes no reason, and the host's steer that
    /// follows carries the user's message.
    fn respond_to_approval(&self, thread_id: &str, request_id: &str, decision: ApprovalDecision, _options: ApprovalResponseOptions) -> Promise<Result<()>> {
        todo!()
    }
    fn respond_to_user_input(&self, thread_id: &str, request_id: &str, answers: Map<String, Value>, _options: UserInputResponseOptions) -> Promise<Result<()>> {
        todo!()
    }
    fn compact(&self, thread_id: &str) -> Promise<Result<()>> {
        todo!()
    }
    fn session_catalog(&self, thread_id: &str) -> Promise<Result<Option<SessionCatalog>>> {
        todo!()
    }
    /// A host-parsed `/goal …` (goals §4.6, §6.2.3). The session is required exactly as `send_turn` requires it: the host's ensure-session step
    /// runs first, and a thread with none is refused, never started here.
    fn goal_command(&self, thread_id: &str, command: HostGoalCommand, options: GoalCommandOptions) -> Promise<Result<GoalCommandResult>> {
        todo!()
    }
    fn read_thread(&self, thread_id: &str) -> Promise<Result<ThreadSnapshot>> {
        todo!()
    }
    /// §7.3's timeline for a resumed thread (E2E finding E6). Stamped here, as every other event is, so the ids and clock come from the one seam a
    /// test can make deterministic.
    fn project_history(&self, snapshot: &ThreadSnapshot) -> Result<Vec<RuntimeEvent>> {
        todo!()
    }
    fn rollback_thread(&self, thread_id: &str, num_turns: i64, target: Option<RollbackTarget>) -> Promise<Result<Option<ProviderSession>>> {
        todo!()
    }
    /// Thread lineage (spec 2026-10-14 §6): `thread/fork` through the last kept turn, inclusive, on a short-lived app-server under the source's
    /// `CODEX_HOME` (`fork.rs`). A live source session is only read (its provider thread wins over the persisted cursor), never stopped.
    fn fork_conversation(&self, input: ForkConversationInput) -> Promise<Result<ForkConversationResult>> {
        todo!()
    }
    fn list_sessions(&self) -> Vec<ProviderSession> {
        self.sessions.borrow().values().map(|session| session.summary()).collect()
    }
    fn has_session(&self, thread_id: &str) -> bool {
        self.sessions.borrow().get(thread_id).is_some_and(|session| session.is_live())
    }
    fn stop_session(&self, thread_id: &str, _options: StopSessionOptions) -> Promise<Result<()>> {
        todo!()
    }
    /// Stop every session, wait for EVERY stop in flight (this call's, an earlier call's, a restart's) and only then end the stream, so no row a
    /// stop writes is pushed at a closed queue.
    fn stop_all(&self) -> Promise<Result<()>> {
        todo!()
    }
    /// `home` is the account the snapshot describes; without it the probe reads the host's own login.
    fn refresh_snapshot(&self, input: RefreshSnapshotInput) -> Promise<Result<ProviderSnapshot>> {
        todo!()
    }
    fn pending_snapshot(&self, checked_at: &str) -> ProviderSnapshot {
        pending_codex_snapshot(checked_at)
    }
    fn mcp_apps(&self) -> Option<Rc<dyn AdapterMcpApps>> {
        self.me.upgrade().map(|adapter| adapter as Rc<dyn AdapterMcpApps>)
    }
    fn events(&self) -> Rc<dyn RuntimeEventStream> {
        self.events.clone()
    }
}

/// An app's requests go to the thread's live session, which is never started here.
impl AdapterMcpApps for CodexAdapter {
    fn model_context(&self) -> bool {
        true
    }
    fn list_tools(&self, thread_id: &str, server: &str) -> Promise<Result<Vec<AdapterMcpTool>>> {
        todo!()
    }
    fn call_tool(&self, thread_id: &str, input: McpAppCallToolInput) -> Promise<Result<McpAppCallToolResult>> {
        todo!()
    }
    fn read_resource(&self, thread_id: &str, input: McpAppReadResourceInput) -> Promise<Result<McpAppResourceContents>> {
        todo!()
    }
    fn set_model_context(&self, thread_id: &str, key: &str, context: Option<McpAppModelContext>) {
        todo!()
    }
}
