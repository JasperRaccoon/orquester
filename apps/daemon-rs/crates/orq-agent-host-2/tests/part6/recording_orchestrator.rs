//! The host's orchestrator with `readThread` recorded and `readHistory` replaced, its subscriptions counted, as http-server.test.ts assigns over them.
use crate::common::*;
use orq_agent_host_1::agent_host::services::{AppendableDomainEvent, ProviderRefreshInput};
use orq_agent_host_boxes_1::agent_host::adapter::RecycleIdleServersResult;
use orq_agent_host_index_1::agent_host::server::extra_routes::AgentHostThreadSummary;
use orq_agent_host_ingestion_2::agent_host::ingestion::{IngestionThreadContext, PlaceholderCheckpoint};
use orq_agent_host_orchestration_1::agent_host::orchestration::launch_config::ThreadLaunchConfig;
use orq_agent_host_orchestration_4::agent_host::orchestration::orchestrator::{
    Orchestrator, ThreadReadOptions, ThreadSubscription, TurnDiffOptions, UpdateThreadInput,
};
use orq_agent_host_store_1::agent_host::orchestration::ownership::{EnterThreadOptions, ThreadExit};
use orq_agent_host_support_1::agent_host::host_protocol::{
    AgentHostBackgroundTask, AgentHostPendingWake, AppendThreadNoticeRequest, CreateHostThreadRequest, ForkHostThreadRequest, ForkHostThreadResponse,
    HostThreadCatalogResponse, SetThreadIdentityRequest, SetThreadIdentityResponse,
};
use rt::LocalBoxFuture;
use rt::events::Subscription;

/// Every call reaches `target`, but a history read once `history` is set.
pub struct RecordingOrchestrator {
    pub target: Rc<dyn Orchestrator>,
    /// The options of every `read_thread`, in order.
    pub reads: RefCell<Vec<ThreadReadOptions>>,
    /// What `read_history` answers instead, its query recorded in `queries`.
    pub history: RefCell<Option<ThreadHistoryPage>>,
    pub queries: RefCell<Vec<ThreadHistoryQuery>>,
    /// The thread of every `subscribe`, in order.
    pub subscribed: RefCell<Vec<String>>,
}
impl RecordingOrchestrator {
    pub fn new(target: Rc<dyn Orchestrator>) -> Rc<Self> {
        Rc::new(Self {
            target,
            reads: RefCell::default(),
            history: RefCell::default(),
            queries: RefCell::default(),
            subscribed: RefCell::default(),
        })
    }
}

macro_rules! forward {
    ($(fn $name:ident($($arg:ident: $ty:ty),*) $(-> $ret:ty)?;)+) => {
        $(fn $name(&self, $($arg: $ty),*) $(-> $ret)? {
            self.target.$name($($arg),*)
        })+
    };
}
impl Orchestrator for RecordingOrchestrator {
    fn read_thread(&self, thread_id: &str, after_seq: Option<i64>, options: ThreadReadOptions) -> Promise<Result<ThreadReadResponse>> {
        self.reads.borrow_mut().push(options);
        self.target.read_thread(thread_id, after_seq, options)
    }
    fn read_history(&self, thread_id: &str, query: ThreadHistoryQuery) -> Promise<Result<ThreadHistoryPage>> {
        match self.history.borrow().clone() {
            Some(page) => {
                self.queries.borrow_mut().push(query);
                Promise::resolved(Ok(page))
            }
            None => self.target.read_history(thread_id, query),
        }
    }
    fn subscribe(&self, thread_id: &str, subscription: ThreadSubscription) -> Promise<Result<Subscription>> {
        self.subscribed.borrow_mut().push(thread_id.to_owned());
        self.target.subscribe(thread_id, subscription)
    }
    forward! {
        fn ready() -> Promise<Result<()>>;
        fn open_gate();
        fn fail_gate(error: Error);
        fn create_thread(request: CreateHostThreadRequest) -> Promise<Result<Rc<ThreadHead>>>;
        fn fork_thread(parent_thread_id: &str, request: ForkHostThreadRequest) -> Promise<Result<ForkHostThreadResponse>>;
        fn update_thread(thread_id: &str, input: UpdateThreadInput) -> Promise<Result<CommandReceiptResponse>>;
        fn set_identity(thread_id: &str, request: SetThreadIdentityRequest) -> Promise<Result<SetThreadIdentityResponse>>;
        fn append_notice(thread_id: &str, request: AppendThreadNoticeRequest) -> Promise<Result<CommandReceiptResponse>>;
        fn delete_thread(thread_id: &str) -> Promise<Result<()>>;
        fn command(thread_id: &str, name: AgentChatCommandName, body: Value) -> Promise<Result<CommandReceiptResponse>>;
        fn agent_rows_frame(thread_id: &str, agent_ids: &[String]) -> Option<AgentRowsFrame>;
        fn read_thread_head(thread_id: &str, query: ThreadHeadQuery) -> Promise<Result<ThreadHeadResponse>>;
        fn search_threads(query: ThreadSearchQuery) -> ThreadSearchResponse;
        fn read_prompts(thread_id: &str, query: ThreadPromptsQuery) -> Promise<Result<ThreadPromptsResponse>>;
        fn read_catalog(thread_id: &str) -> Promise<Result<HostThreadCatalogResponse>>;
        fn read_prompt_text(thread_id: &str, message_id: &str) -> Promise<Result<Option<ThreadPromptTextResponse>>>;
        fn read_item(thread_id: &str, item_id: &str) -> Promise<Result<Option<ThreadItem>>>;
        fn mcp_app_request(thread_id: &str, operation: McpAppOperation, body: Value) -> Promise<Result<Value>>;
        fn read_tool_output(thread_id: &str, item_id: &str) -> Promise<Result<Option<ThreadItemOutputResponse>>>;
        fn read_tool_output_window(thread_id: &str, item_id: &str, window: ThreadItemOutputWindowQuery)
            -> Promise<Result<Option<ThreadItemOutputWindowResponse>>>;
        fn read_turn_diff(thread_id: &str, turn_count: i64, options: TurnDiffOptions) -> Promise<Result<Option<TurnDiffResponse>>>;
        fn summary(thread_id: &str) -> Option<AgentHostThreadSummary>;
        fn providers() -> Vec<Rc<ProviderSnapshot>>;
        fn providers_change_count() -> i64;
        fn refresh_provider(adapter_id: AgentAdapterId, input: ProviderRefreshInput) -> Promise<Result<RefreshProviderResponse>>;
        fn live_thread_ids() -> Vec<String>;
        fn active_turn_thread_ids() -> Vec<String>;
        fn background_work_thread_ids() -> Vec<String>;
        fn pending_wakes() -> Vec<AgentHostPendingWake>;
        fn background_tasks() -> Vec<AgentHostBackgroundTask>;
        fn begin_teardown();
        fn hold_continuing_goals() -> Promise<Result<Vec<String>>>;
        fn resume_goal_sessions_after_handover(thread_ids: &[String]) -> Promise<Result<Vec<String>>>;
        fn recycle_idle_open_code_servers(pool_key: Option<&str>) -> Promise<Result<RecycleIdleServersResult>>;
        fn note_session_tools_warning(thread_id: &str, detail: &str);
        fn retire() -> Promise<Result<Vec<String>>>;
        fn unretire() -> Promise<Result<Vec<String>>>;
        fn adopt_thread(thread_id: &str) -> Promise<Result<bool>>;
        fn owned_thread_ids() -> Option<Vec<String>>;
        fn is_retiring() -> bool;
        fn enter_thread(thread_id: &str, options: EnterThreadOptions) -> Promise<Result<ThreadExit>>;
        fn mark_threads_for_continuation() -> Promise<Result<Vec<String>>>;
        fn clear_continuation_markers(thread_ids: &[String]) -> Promise<Result<()>>;
        fn reconcile() -> Promise<()>;
        fn consume(adapter: Rc<dyn AgentAdapter>) -> Promise<()>;
        fn drain() -> Promise<Result<()>>;
        fn stop() -> Promise<Result<()>>;
        fn thread_context(thread_id: &str) -> Option<IngestionThreadContext>;
        fn placeholder_checkpoint(thread_id: &str, turn_id: &str) -> Option<PlaceholderCheckpoint>;
        fn on_account_event(event: &RuntimeEvent);
        fn launch_config(thread_id: &str) -> Option<Rc<ThreadLaunchConfig>>;
        fn profile_leases() -> Vec<String>;
        fn launch_config_for_cwd(cwd: &str) -> Option<Rc<ThreadLaunchConfig>>;
        fn ingestion_sink(thread_id: &str, events: Vec<AppendableDomainEvent>) -> Promise<Result<()>>;
    }
}
