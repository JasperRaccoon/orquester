//! Reads that are not a history page: the snapshot, the replay, the head, items and tool output, prompts, search, the summary, what ingestion asks, and
//! the provider snapshots (orchestrator.ts 5835–6958 without `history`'s, 9675–9721, 9901–9920, 10550–10567).
use super::state::*;
use super::*;
use orq_agent_host_index_1::agent_host::index::IndexedItemPosition;
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::AgentChatCommandError;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentChatGoalSummary, DomainEvent, PendingApproval, PendingUserInput, ThreadHistoryBounds, ThreadSnapshotPayload,
};

impl Core {
    /// The full snapshot (§5.6 slimming applied), with the bounds of the history below it.
    pub(crate) fn snapshot_of(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Result<ThreadSnapshotPayload> {
        todo!()
    }

    /// Where the retained window begins, and whether anything older exists.
    pub(crate) fn history_bounds_of(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> ThreadHistoryBounds {
        todo!()
    }

    /// `?window=recent`: the snapshot cut to the latest turns, once the index can serve what is cut; the full one otherwise.
    pub(crate) async fn recent_snapshot_of(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Result<ThreadSnapshotPayload> {
        todo!()
    }

    /// The cut itself; `None` when nothing is cut or the index cannot place the cut.
    pub(crate) fn bounded_snapshot(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        index: &Rc<dyn ThreadIndex>,
        snapshot: &ThreadSnapshotPayload,
    ) -> Option<ThreadSnapshotPayload> {
        todo!()
    }

    pub(crate) fn search_threads(self: &Rc<Self>, query: ThreadSearchQuery) -> ThreadSearchResponse {

        todo!()
    }

    pub(crate) fn read_prompts(self: &Rc<Self>, thread_id: &str, query: ThreadPromptsQuery) -> Promise<Result<ThreadPromptsResponse>> {
        todo!()
    }

    pub(crate) fn read_prompt_text(self: &Rc<Self>, thread_id: &str, message_id: &str) -> Promise<Result<Option<ThreadPromptTextResponse>>> {
        todo!()
    }

    /// A cut prompt's whole text, off its own log line; `None` when the line is not that message's.
    pub(crate) async fn prompt_line_text(
        self: &Rc<Self>,
        thread_id: &str,
        message_id: &str,
        line: IndexedItemPosition,
    ) -> Result<Option<String>> {
        todo!()
    }

    pub(crate) fn read_catalog(self: &Rc<Self>, thread_id: &str) -> Promise<Result<HostThreadCatalogResponse>> {

        todo!()
    }

    pub(crate) fn read_thread_head(self: &Rc<Self>, thread_id: &str, query: ThreadHeadQuery) -> Promise<Result<ThreadHeadResponse>> {
        todo!()
    }

    pub(crate) fn read_thread(
        self: &Rc<Self>,
        thread_id: &str,
        after_seq: Option<i64>,
        options: ThreadReadOptions,
    ) -> Promise<Result<ThreadReadResponse>> {
        todo!()
    }

    pub(crate) fn agent_rows_frame(self: &Rc<Self>, thread_id: &str, agent_ids: &[String]) -> Option<AgentRowsFrame> {
        todo!()
    }

    /// Snapshot-or-replay is the SERVER's decision (§6.3): the slimmed events after `after_seq` when the range is within BOTH budgets, else `None` (a
    /// snapshot). A range holding the thread's creation or a revert, or an `after_seq` above the head, forces a snapshot too.
    pub(crate) async fn measure_replay(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, after_seq: i64) -> Result<Option<Vec<Rc<DomainEvent>>>> {
        todo!()
    }

    pub(crate) fn mcp_app_request(self: &Rc<Self>, thread_id: &str, operation: McpAppOperation, body: Value) -> Promise<Result<Value>> {

        todo!()
    }

    pub(crate) fn read_item(self: &Rc<Self>, thread_id: &str, item_id: &str) -> Promise<Result<Option<ThreadItem>>> {
        todo!()
    }

    pub(crate) fn read_tool_output(self: &Rc<Self>, thread_id: &str, item_id: &str) -> Promise<Result<Option<ThreadItemOutputResponse>>> {
        todo!()
    }

    pub(crate) fn read_tool_output_window(
        self: &Rc<Self>,
        thread_id: &str,
        item_id: &str,
        window: ThreadItemOutputWindowQuery,
    ) -> Promise<Result<Option<ThreadItemOutputWindowResponse>>> {
        todo!()
    }

    pub(crate) fn read_turn_diff(
        self: &Rc<Self>,
        thread_id: &str,
        turn_count: i64,
        options: TurnDiffOptions,
    ) -> Promise<Result<Option<TurnDiffResponse>>> {
        todo!()
    }

    pub(crate) fn summary(self: &Rc<Self>, thread_id: &str) -> Option<AgentHostThreadSummary> {
        todo!()
    }

    /// goals §4.7: the goal the summary shows; `None` without an unfinished one.
    pub(crate) fn goal_summary_of(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: &ThreadHead) -> Option<AgentChatGoalSummary> {
        todo!()
    }

    pub(crate) fn thread_context(self: &Rc<Self>, thread_id: &str) -> Option<IngestionThreadContext> {

        todo!()
    }

    pub(crate) fn placeholder_checkpoint(self: &Rc<Self>, thread_id: &str, turn_id: &str) -> Option<PlaceholderCheckpoint> {
        todo!()
    }

    pub(crate) fn launch_config(self: &Rc<Self>, thread_id: &str) -> Option<Rc<ThreadLaunchConfig>> {
        todo!()
    }

    pub(crate) fn launch_config_for_cwd(self: &Rc<Self>, cwd: &str) -> Option<Rc<ThreadLaunchConfig>> {
        todo!()
    }

    pub(crate) fn adapter_for_thread(self: &Rc<Self>, thread_id: &str) -> Option<AgentAdapterId> {
        todo!()
    }

    /// Keeps the thread's live usage reading for its summary. True when the event may move the provider snapshot: the thread runs on the daemon user's own
    /// login, or the event is no reading.
    pub(crate) fn record_live_usage_limits(self: &Rc<Self>, event: &RuntimeEvent) -> bool {
        todo!()
    }

    pub(crate) fn on_account_event(self: &Rc<Self>, event: &RuntimeEvent) {
        todo!()
    }

    pub(crate) fn subscribe(self: &Rc<Self>, thread_id: &str, subscription: ThreadSubscription) -> Promise<Result<Subscription>> {
        todo!()
    }

    pub(crate) fn refresh_provider(
        self: &Rc<Self>,
        adapter_id: AgentAdapterId,
        input: ProviderRefreshInput,
    ) -> Promise<Result<RefreshProviderResponse>> {
        todo!()
    }

    pub(crate) fn recycle_idle_open_code_servers(self: &Rc<Self>, pool_key: Option<&str>) -> Promise<Result<RecycleIdleServersResult>> {
        todo!()
    }

    pub(crate) fn note_session_tools_warning(self: &Rc<Self>, thread_id: &str, detail: &str) {
        todo!()
    }
}

/// The read's `agent_rows` step.
pub(crate) fn with_on_demand_agent_rows(read: ThreadReadOptions, snapshot: ThreadSnapshotPayload) -> ThreadSnapshotPayload {
    todo!()
}

/// 503 `INDEX_UNAVAILABLE`: no usable index.
pub(crate) fn index_unavailable() -> AgentChatCommandError {
    todo!()
}

/// 503 `INDEX_UNAVAILABLE`: the prompts could not be read now.
pub(crate) fn prompts_unreadable() -> AgentChatCommandError {
    todo!()
}

/// The window's rows as a read ships them (§5.6): activities projected and slimmed, messages as they are.
pub(crate) fn slim_items_for_read(items: &[ThreadItem]) -> Vec<ThreadItem> {
    todo!()
}

/// A pending approval's short label for the notification.
pub(crate) fn approval_title(approval: &PendingApproval) -> String {
    todo!()
}

/// A pending question's short label for the notification.
pub(crate) fn question_title(question: &PendingUserInput) -> String {
    todo!()
}
