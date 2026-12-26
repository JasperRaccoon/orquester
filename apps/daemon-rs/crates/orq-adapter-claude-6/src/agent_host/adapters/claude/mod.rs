//! Port of apps/daemon/src/agent-host/adapters/claude/index.ts
//!
//! Agent host: the Claude adapter (spec §4.5 Claude).
//!
//! Ported from T3 Code (MIT): `apps/server/src/provider/Layers/ClaudeAdapter.ts` and `apps/server/src/provider/Layers/ClaudeProvider.ts`,
//! corrected against the traffic captured from the CLI installed on this host (`apps/daemon/test/fixtures/claude/README.md`).
//!
//! The SDK's `query()` drives one CLI per thread with a streaming input kept open across turns; `path_to_claude_code_executable` is always the
//! registry-resolved `claude`, never the SDK's bundled copy (§10); env is `CLAUDE_CONFIG_DIR` only, because relocating `HOME` also relocates
//! the keychain lookup and the CLI then reports "Not logged in" (§4.5).
pub mod project_history;

/// §3.2 layer one: the pending seed the snapshot registry reads at construction.
pub use orq_adapter_claude_4::agent_host::adapters::claude::probe::pending_claude_snapshot;
pub use orq_adapter_claude_4::agent_host::adapters::claude::probe::{CLAUDE_CAPABILITIES, CLAUDE_REF_IDS};

use self::project_history::{ProjectHistoryDeps, project_claude_history};
use indexmap::IndexMap;
use orq_adapter_claude_1::agent_host::adapters::claude::usage::ClaudeScopedLimitNames;
use orq_adapter_claude_3::agent_host::adapters::claude::cursor::ClaudeResumeCursor;
use orq_adapter_claude_4::agent_host::adapters::claude::deps::{ClaudeAdapterDeps, default_claude_adapter_deps};
use orq_adapter_claude_5::agent_host::adapters::claude::async_queue::AsyncEventQueue;
use orq_adapter_claude_5::agent_host::adapters::claude::session::ClaudeSession;
use orq_agent_host_boxes_1::agent_host::adapter::{
    AdapterContext, AdapterMethods, AgentAdapter, ApprovalResponseOptions, ForkConversationInput, ForkConversationResult, RefreshSnapshotInput,
    RollbackTarget, RuntimeEventStream, SendTurnInput, SendTurnResult, SessionCatalog, StartSessionInput, StopSessionOptions,
    UserInputResponseOptions,
};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AdapterCapabilities, AgentAdapterId, ApprovalDecision, ProviderSession, ProviderSnapshot, RuntimeEvent, ThreadSnapshot, WorkspaceSnapshot,
};
use rt::{Promise, Result};
use serde_json::{Map, Value};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// The registry id whose `bin` the SDK is pointed at.
const DEFAULT_REF_ID: &str = "claude";

/// What a thread's session was last started with, and the cursor a recovery resumes from. Holds the start's whole input: no `Debug`.
#[derive(Clone)]
struct StartRecord {
    input: StartSessionInput,
    cursor: Option<ClaudeResumeCursor>,
}

/// The last snapshot a probe built, under the probe key it was built for.
struct CachedSnapshot {
    snapshot: ProviderSnapshot,
    /// `binaryPath\0configDir\0cwd`.
    key: String,
    /// Epoch ms.
    at_ms: i64,
}

/// The adapter. Private: the host and the tests know it as an [`AgentAdapter`]. No borrow of a field is held while a session, the queue or the
/// context is called.
struct ClaudeAdapter {
    me: Weak<ClaudeAdapter>,
    context: AdapterContext,
    deps: ClaudeAdapterDeps,
    events: Rc<AsyncEventQueue<RuntimeEvent>>,
    /// By thread id. A session leaves the map when it reports itself closed, unless a later one of the thread took its place.
    sessions: RefCell<IndexMap<String, Rc<ClaudeSession>>>,
    /// By thread id; kept past the session's end, for the lazy recovery (§4.1).
    starts: RefCell<IndexMap<String, StartRecord>>,
    cached: RefCell<Option<CachedSnapshot>>,
    /// Keyed by the probe key, not a single slot: a Settings-wide probe and a per-project probe issued together must not hand one caller the
    /// other's snapshot, which silently dropped the §4.6.4 per-cwd overlay for that call.
    in_flight: RefCell<IndexMap<String, Promise<Result<ProviderSnapshot>>>>,
    scoped_limit_names: RefCell<ClaudeScopedLimitNames>,
    workspace_snapshots: RefCell<Vec<WorkspaceSnapshot>>,
    /// A session saw its usage limits change: the cached snapshot is no longer fresh.
    usage_stale: Cell<bool>,
}

/// The Claude adapter over `context`, an `AdapterFactory`: [`create_claude_adapter_with`] production's deps.
pub async fn create_claude_adapter(context: AdapterContext) -> Result<Rc<dyn AgentAdapter>> {
    create_claude_adapter_with(context, default_claude_adapter_deps()).await
}

/// The tested seam. Production calls [`create_claude_adapter`]; the lifecycle tests inject a scripted `query` and a fake `spawn` so the real
/// adapter runs against a peer that speaks the same surface (§9). Starts nothing and never fails; a host abort stops every session and then
/// ends the event stream.
pub async fn create_claude_adapter_with(context: AdapterContext, deps: ClaudeAdapterDeps) -> Result<Rc<dyn AgentAdapter>> {
    let adapter = Rc::new_cyclic(|me: &Weak<ClaudeAdapter>| ClaudeAdapter {
        me: me.clone(),
        context,
        deps,
        events: Rc::new(AsyncEventQueue::new()),
        sessions: RefCell::default(),
        starts: RefCell::default(),
        cached: RefCell::default(),
        in_flight: RefCell::default(),
        scoped_limit_names: RefCell::default(),
        workspace_snapshots: RefCell::default(),
        usage_stale: Cell::new(false),
    });
    if adapter.context.signal.aborted() {
        // An `abort` listener added to an ALREADY aborted signal never fires, so a host shutting down during adapter acquisition would leave
        // every session running and the ingestion iterator hanging on a queue nobody closes.
        adapter.on_host_abort();
    } else {
        let me = adapter.me.clone();
        adapter.context.signal.on_abort(move |_| {
            if let Some(adapter) = me.upgrade() {
                adapter.on_host_abort();
            }
        });
    }
    Ok(adapter)
}

impl ClaudeAdapter {
    fn session(&self, thread_id: &str) -> Option<Rc<ClaudeSession>> {
        self.sessions.borrow().get(thread_id).cloned()
    }

    /// Stop every session, then end the event stream, whether or not the stops succeeded.
    fn on_host_abort(&self) {
        let (stopped, events, logger) = (self.stop_all(), self.events.clone(), self.context.logger.clone());
        rt::spawn(async move {
            if let Err(error) = stopped.await {
                logger.error("claude: failed to stop sessions on host shutdown", Some((&error).into()));
            }
            events.close();
        })
        .detach();
    }
}

impl AgentAdapter for ClaudeAdapter {
    fn id(&self) -> AgentAdapterId {
        AgentAdapterId::Claude
    }
    fn capabilities(&self) -> Rc<AdapterCapabilities> {
        Rc::new(CLAUDE_CAPABILITIES)
    }
    fn methods(&self) -> AdapterMethods {
        AdapterMethods {
            start_rewound_session: true,
            background_tasks: true,
            stop_task: true,
            session_catalog: true,
            project_history: true,
            fork_conversation: true,
            ..Default::default()
        }
    }

    /// One live session per thread: a resume cursor must never be advanced by two processes (§3.1), so a live one is stopped first.
    fn start_session(&self, input: StartSessionInput) -> Promise<Result<ProviderSession>> {
        todo!()
    }
    fn start_rewound_session(&self, input: StartSessionInput, target: RollbackTarget) -> Promise<Result<ProviderSession>> {
        todo!()
    }
    fn send_turn(&self, input: SendTurnInput) -> Promise<Result<SendTurnResult>> {
        todo!()
    }
    fn interrupt_turn(&self, thread_id: &str, turn_id: Option<&str>) -> Promise<Result<()>> {
        todo!()
    }
    fn respond_to_approval(&self, thread_id: &str, request_id: &str, decision: ApprovalDecision, options: ApprovalResponseOptions) -> Promise<Result<()>> {
        todo!()
    }
    fn respond_to_user_input(&self, thread_id: &str, request_id: &str, answers: Map<String, Value>, _options: UserInputResponseOptions) -> Promise<Result<()>> {
        todo!()
    }
    fn compact(&self, thread_id: &str) -> Promise<Result<()>> {
        todo!()
    }
    fn background_tasks(&self, thread_id: &str, tool_use_id: Option<&str>) -> Promise<Result<bool>> {
        todo!()
    }
    fn session_catalog(&self, thread_id: &str) -> Promise<Result<Option<SessionCatalog>>> {
        todo!()
    }
    fn stop_task(&self, thread_id: &str, task_id: &str) -> Promise<Result<()>> {
        todo!()
    }
    /// A thread whose session is gone has no provider-side items to reconcile; an empty snapshot is the truthful answer (§4.1).
    fn read_thread(&self, thread_id: &str) -> Promise<Result<ThreadSnapshot>> {
        todo!()
    }
    /// §E6: a resumed thread replays nothing onto the message stream, so its timeline is rebuilt from the provider's own transcript instead.
    /// Pure: the reading happened in `read_thread`.
    fn project_history(&self, snapshot: &ThreadSnapshot) -> Result<Vec<RuntimeEvent>> {
        Ok(project_claude_history(snapshot, &ProjectHistoryDeps { clock: self.context.clock.clone(), ids: self.context.ids.clone() }))
    }
    fn rollback_thread(&self, thread_id: &str, num_turns: i64, target: Option<RollbackTarget>) -> Promise<Result<Option<ProviderSession>>> {
        todo!()
    }
    /// Thread lineage (spec 2026-10-14 §6): the SDK's `forkSession`, cut by turn id (`fork.rs`). A live source session's own cursor wins over
    /// the persisted one (Claude's moves with every assistant message), and its compaction record decides whether the cut is still reachable.
    /// The fork is written under the source's config dir, the home the child runs in.
    fn fork_conversation(&self, input: ForkConversationInput) -> Promise<Result<ForkConversationResult>> {
        todo!()
    }

    fn list_sessions(&self) -> Vec<ProviderSession> {
        let sessions: Vec<_> = self.sessions.borrow().values().cloned().collect();
        sessions.iter().map(|session| session.session()).collect()
    }
    fn has_session(&self, thread_id: &str) -> bool {
        self.session(thread_id).is_some_and(|session| session.is_alive())
    }
    fn wants_session_restart(&self, thread_id: &str) -> bool {
        self.session(thread_id).is_some_and(|session| session.wants_restart())
    }
    fn background_task_live(&self, thread_id: &str, task_id: &str) -> Option<bool> {
        match self.session(thread_id) {
            Some(session) if session.is_alive() => session.normalizer.background_task_live(task_id),
            // The CLI that ran it is gone: so is every shell and agent it ran.
            _ => Some(false),
        }
    }
    fn stop_session(&self, thread_id: &str, _options: StopSessionOptions) -> Promise<Result<()>> {
        todo!()
    }
    fn stop_all(&self) -> Promise<Result<()>> {
        todo!()
    }

    /// Refreshes are serialised per probe key: two clients opening Settings must not run two probes (§3.2).
    fn refresh_snapshot(&self, input: RefreshSnapshotInput) -> Promise<Result<ProviderSnapshot>> {
        todo!()
    }
    fn pending_snapshot(&self, checked_at: &str) -> ProviderSnapshot {
        pending_claude_snapshot(checked_at)
    }
    fn events(&self) -> Rc<dyn RuntimeEventStream> {
        self.events.clone()
    }
}
