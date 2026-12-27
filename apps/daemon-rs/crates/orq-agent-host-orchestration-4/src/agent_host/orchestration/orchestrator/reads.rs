//! Reads that are not a history page: the snapshot, the replay, the head, items and tool output, prompts, search, the summary, what ingestion asks, and
//! the provider snapshots (orchestrator.ts 5835–6958 without `history`'s, 9675–9721, 9901–9920, 10550–10567).
use super::commands::has_actionable_proposed_plan;
use super::commit::ActivityInput;
use super::history::{anchor_turn_of, block_cursor, turn_cut_of, window_boundary};
use super::state::*;
use super::*;
use orq_agent_host_1::agent_host::mcp_apps::{McpAppRequestDeps, run_mcp_app_request};
use orq_agent_host_1::agent_host::services::{EventByteRange, ReadTurnDiffInput};
use orq_agent_host_checkpoints_1::agent_host::checkpoints::{CheckpointRefUnavailableError, CheckpointTurnRangeError};
use orq_agent_host_index_1::agent_host::index::{
    IndexCoverage, IndexedItemPosition, IndexedPromptLookup, LatestSeqsQuery, PromptsInput, SearchInput,
};
use orq_agent_host_index_1::agent_host::server::extra_routes::{
    AgentHostPendingRequest, AgentHostPendingRequestKind, AgentHostThreadUsageLimits,
};
use orq_agent_host_ingestion_1::agent_host::ingestion::coalesce::{project_snapshot_activities, slim_activity_event};
use orq_agent_host_orchestration_1::agent_host::orchestration::errors::AgentChatCommandError;
use orq_agent_host_orchestration_3::agent_host::orchestration::wire_window::{trim_to_wire_window, wire_window_cut};
use orq_agent_host_store_1::agent_host::store::tool_output::{join_tool_output, tool_output_window};
use orq_agent_host_support_2::agent_host::support::deadline::{AGENT_HOST_DEADLINES, DeadlineOptions, with_deadline};
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AGENT_CHAT_REPLAY_MAX_EVENTS, AGENT_CHAT_REPLAY_PAYLOAD_BUDGET_BYTES, AGENT_ROWS_FRAME_MAX_BYTES, AgentChatErrorCode, AgentChatGoalSummary,
    AgentChatSessionSummaryFields, AgentRowsFrameInput, DelegateView, DomainEvent, DomainEventBody, LatestTurnSummary, PendingApproval,
    PendingUserInput, ProviderRequestKind, ProviderUsageWindow, THREAD_PROMPTS_DEFAULT_LIMIT, THREAD_SEARCH_MAX_RESULTS, ThreadActivityTone,
    ThreadHeadSource, ThreadHistoryBounds, ThreadLineageRelation, ThreadMessageRole, ThreadSnapshotPayload, agent_rows_frame_of,
    delegate_preview_of, encode_history_cursor, idle_compaction_candidate_of, is_unfinished_goal, omit_on_demand_agent_rows,
    recallable_prompt_text, thread_head_of, to_thread_snapshot, usage_limit_notice_of,
};
use rt::str16;
use std::borrow::Cow;

impl Core {
    /// The full snapshot (§5.6 slimming applied), with the bounds of the history below it.
    pub(crate) fn snapshot_of(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Result<ThreadSnapshotPayload> {
        let payload = to_thread_snapshot(&runtime.state.borrow())?;
        // §5.6's two snapshot-time drops are not applied on the write path, so the read applies them: a superseded `tool.updated` and a stale
        // `context-window.updated` never reach a client that loads the thread cold. The full payload is persisted and slimmed on the way to the wire: this
        // is the snapshot half of the choke point (`stream.rs` is the live half); `GET …/items/:itemId` stays unslimmed and is what "load full output"
        // reads.
        let items = slim_items_for_read(&payload.items);
        let head = Rc::unwrap_or_clone(self.with_head_only_state(runtime, Rc::new(payload.head)));
        Ok(ThreadSnapshotPayload { head, items, history: Some(self.history_bounds_of(runtime)), ..payload })
    }

    /// Where the retained window begins, and whether anything older exists.
    pub(crate) fn history_bounds_of(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> ThreadHistoryBounds {
        let Some(index) = self.index().filter(|index| index.available()) else {
            return ThreadHistoryBounds { indexed: Some(false), ..Default::default() };
        };
        // TS answers the bounds of no index when a read throws: `ThreadIndex`'s methods never fail.
        let total_turns = index.total_turns(&runtime.id);
        let boundary = window_boundary(&runtime.state.borrow(), &*index, &runtime.id);
        let anchored = boundary.and_then(|boundary| Some((boundary, anchor_turn_of(&*index, &runtime.id, boundary.end.seq)?)));
        let Some((boundary, anchor)) = anchored else {
            return ThreadHistoryBounds { indexed: Some(true), total_turns, ..Default::default() };
        };
        let has_older = index.has_items_before(&runtime.id, boundary.end.seq);
        ThreadHistoryBounds {
            indexed: Some(true),
            has_older,
            // A boundary no cursor can name: the client asks without one.
            before_cursor: (has_older && boundary.named)
                .then(|| encode_history_cursor(&block_cursor(&runtime.id, &anchor, boundary.end.seq))),
            oldest_retained_ordinal: Some(anchor.ordinal),
            total_turns,
            window_cut: None,
            origin: rt::Origin::new(),
        }
    }

    /// `?window=recent`: the snapshot cut to the latest turns, once the index can serve what is cut; the full one otherwise.
    pub(crate) async fn recent_snapshot_of(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>) -> Result<ThreadSnapshotPayload> {
        let Some(index) = self.index().filter(|index| index.available()) else {
            return self.snapshot_of(runtime);
        };
        let seq = runtime.state.borrow().seq;
        let coverage = index.coverage(&runtime.id, seq).await;
        // Read after the wait: the snapshot is never newer than the coverage it is judged by, bar rows landed since, which the index may not place yet and
        // so stay.
        let mut snapshot = self.snapshot_of(runtime)?;
        if coverage != IndexCoverage::Complete || !snapshot.history.as_ref().is_some_and(|history| history.indexed == Some(true)) {
            return Ok(snapshot);
        }
        if let Some((items, history)) = self.bounded_snapshot(runtime, &index, &snapshot) {
            snapshot.items = items;
            snapshot.history = history.or(snapshot.history);
        }
        Ok(snapshot)
    }

    /// The cut itself: the rows left, and the bounds when they move. `None` when nothing is cut or the index cannot place the cut.
    pub(crate) fn bounded_snapshot(
        self: &Rc<Self>,
        runtime: &Rc<ThreadRuntime>,
        index: &Rc<dyn ThreadIndex>,
        snapshot: &ThreadSnapshotPayload,
    ) -> Option<(Vec<ThreadItem>, Option<ThreadHistoryBounds>)> {
        let history = snapshot.history.as_ref()?;
        let cut = wire_window_cut(&snapshot.turns, &snapshot.items)?;
        let (thread_id, index) = (runtime.id.as_str(), &**index);
        let end_seq = turn_cut_of(index, thread_id, cut.oldest_kept.turn_id)?.seq;
        // The cut lies past the thread's latest revert, so the cursor names a line no revert removed. A page holds at least one activity: below a cut with
        // none there is no page at all.
        if end_seq <= index.latest_revert_seq(thread_id) || !index.has_items_before(thread_id, end_seq) {
            return None;
        }
        // Only rows whose every line lies below the cut go, so the pages below it fold each of them whole. A row the index cannot place stays.
        let items = trim_to_wire_window(&snapshot.items, &cut, |candidates| {
            // One read per table for every candidate: the latest line of each.
            let mut ids = LatestSeqsQuery::default();
            for item in candidates {
                match item {
                    ThreadItem::Activity(activity) => ids.activities.push(activity.id.clone()),
                    ThreadItem::Message(message) => ids.messages.push(message.id.clone()),
                }
            }
            let latest = index.latest_seqs(thread_id, &ids);
            let below = |item: &ThreadItem| {
                let seqs = if matches!(item, ThreadItem::Activity(_)) { &latest.activities } else { &latest.messages };
                seqs.get(item.id()).is_some_and(|seq| *seq < end_seq)
            };
            candidates.iter().map(below).collect()
        })?;
        // The cursor is the window's own when that already ends at or above the cut (the pages below it hold those rows already).
        let boundary = window_boundary(&runtime.state.borrow(), index, thread_id);
        if boundary.is_some_and(|boundary| boundary.end.seq >= end_seq) && history.has_older {
            return Some((items, None));
        }
        let anchor = anchor_turn_of(index, thread_id, end_seq)?;
        let cursor = encode_history_cursor(&block_cursor(thread_id, &anchor, end_seq));
        let bounds = ThreadHistoryBounds {
            indexed: Some(true),
            has_older: true,
            before_cursor: Some(cursor.clone()),
            oldest_retained_ordinal: Some(anchor.ordinal),
            total_turns: history.total_turns,
            // A client whose window evicts since asks without the cursor: with this, never below it.
            window_cut: Some(cursor),
            origin: rt::Origin::new(),
        };
        Some((items, Some(bounds)))
    }

    pub(crate) fn search_threads(self: &Rc<Self>, query: ThreadSearchQuery) -> ThreadSearchResponse {
        let query_text = query.q;
        let Some(index) = self.index().filter(|index| index.available()) else {
            return ThreadSearchResponse { query: query_text, hits: Vec::new(), truncated: false, indexed: false };
        };
        if str16::trim(&query_text).is_empty() {
            return ThreadSearchResponse { query: query_text, hits: Vec::new(), truncated: false, indexed: true };
        }
        let limit = query.limit.unwrap_or(THREAD_SEARCH_MAX_RESULTS).clamp(1, THREAD_SEARCH_MAX_RESULTS);
        let hits = index.search(SearchInput { q: query_text.clone(), limit: limit as f64, project_path: query.project_path });
        ThreadSearchResponse { query: query_text, truncated: hits.len() as i64 >= limit, hits, indexed: true }
    }

    pub(crate) fn read_prompts(self: &Rc<Self>, thread_id: &str, query: ThreadPromptsQuery) -> Promise<Result<ThreadPromptsResponse>> {
        let (core, thread_id) = (self.clone(), thread_id.to_owned());
        self.when_ready(move || async move {
            let runtime = core.load_runtime(&thread_id).await?;
            core.require_head(&runtime)?;
            let unindexed = ThreadPromptsResponse { thread_id: thread_id.clone(), prompts: Vec::new(), before: None, indexed: false, catching_up: None };
            let Some(index) = core.index() else {
                return Ok(unindexed);
            };
            // Served only once the index holds every line of the thread's log: a page of a partly indexed thread reads exactly like the whole list, and the
            // client keeps it as such. Never an empty page for "cannot answer".
            let seq = runtime.state.borrow().seq;
            match index.coverage(&thread_id, seq).await {
                IndexCoverage::CatchingUp => return Ok(ThreadPromptsResponse { catching_up: Some(true), ..unindexed }),
                IndexCoverage::Unavailable | IndexCoverage::Behind => return Ok(unindexed),
                IndexCoverage::Failed => return Err(prompts_unreadable().into()),
                IndexCoverage::Complete => {}
            }
            let input = PromptsInput { before: query.before, limit: query.limit.unwrap_or(THREAD_PROMPTS_DEFAULT_LIMIT) as f64 };
            let page = index.prompts(&thread_id, input).ok_or_else(prompts_unreadable)?;
            Ok(ThreadPromptsResponse { thread_id, prompts: page.prompts, before: page.before, indexed: true, catching_up: None })
        })
    }

    pub(crate) fn read_prompt_text(self: &Rc<Self>, thread_id: &str, message_id: &str) -> Promise<Result<Option<ThreadPromptTextResponse>>> {
        let (core, thread_id, message_id) = (self.clone(), thread_id.to_owned(), message_id.to_owned());
        self.when_ready(move || async move {
            let runtime = core.load_runtime(&thread_id).await?;
            core.require_head(&runtime)?;
            let Some(index) = core.index() else {
                return Err(prompts_unreadable().into());
            };
            let seq = runtime.state.borrow().seq;
            if index.coverage(&thread_id, seq).await != IndexCoverage::Complete {
                return Err(prompts_unreadable().into());
            }
            let prompt = match index.prompt(&thread_id, &message_id) {
                IndexedPromptLookup::Failed => return Err(prompts_unreadable().into()),
                IndexedPromptLookup::Absent => return Ok(None),
                IndexedPromptLookup::Found(prompt) => prompt,
            };
            if !prompt.cut {
                return Ok(Some(ThreadPromptTextResponse { message_id, text: prompt.text, truncated: false }));
            }
            // A message written more than once (a history replayed twice) has no single line holding its latest text, so there the index's copy stands and
            // says it is `truncated`.
            let whole =
                if prompt.last_seq == prompt.line.seq { core.prompt_line_text(&thread_id, &message_id, prompt.line).await } else { None };
            let truncated = whole.is_none();
            Ok(Some(ThreadPromptTextResponse { message_id, text: whole.unwrap_or(prompt.text), truncated }))
        })
    }

    /// A cut prompt's whole text, off its own log line; `None` when the line is not that message's.
    pub(crate) async fn prompt_line_text(
        self: &Rc<Self>,
        thread_id: &str,
        message_id: &str,
        line: IndexedItemPosition,
    ) -> Option<String> {
        let range = EventByteRange { from_byte: line.byte_offset, to_byte: line.byte_offset + line.byte_length };
        let read = match self.store.read_event_range(thread_id, range).await {
            Ok(read) => read,
            Err(error) => {
                let message = format!("agent-host: a prompt of {thread_id} could not be read from its log");
                self.logger.warn(&message, Some((&error).into()));
                return None;
            }
        };
        let event = read.events.first().filter(|event| !read.truncated && event.seq == line.seq)?;
        match &event.body {
            DomainEventBody::ThreadMessageSent(payload) if payload.message_id == message_id && payload.role == ThreadMessageRole::User => {
                recallable_prompt_text(&payload.text)
            }
            _ => None,
        }
    }

    pub(crate) fn read_catalog(self: &Rc<Self>, thread_id: &str) -> Promise<Result<HostThreadCatalogResponse>> {
        let (core, thread_id) = (self.clone(), thread_id.to_owned());
        self.when_ready(move || async move {
            let runtime = core.load_runtime(&thread_id).await?;
            let head = core.require_head(&runtime)?;
            let none = HostThreadCatalogResponse { live: false, slash_commands: Vec::new(), skills: Vec::new() };
            let adapter = core.adapter_for(head.adapter)?;
            if !adapter.methods().session_catalog {
                return Ok(none);
            }
            let id = runtime.id.clone();
            let asking = async move { adapter.session_catalog(&id).await };
            let deadline = DeadlineOptions::new("agent-host/session-catalog", AGENT_HOST_DEADLINES.auth_probe_ms);
            match with_deadline(asking, deadline).await {
                Ok(Some(catalog)) => {
                    Ok(HostThreadCatalogResponse { live: true, slash_commands: catalog.slash_commands, skills: catalog.skills })
                }
                Ok(None) => Ok(none),
                Err(error) => {
                    let message = format!("agent-host: the session catalog of {thread_id} could not be read");
                    core.logger.warn(&message, Some((&error).into()));
                    Ok(none)
                }
            }
        })
    }

    pub(crate) fn read_thread_head(self: &Rc<Self>, thread_id: &str, query: ThreadHeadQuery) -> Promise<Result<ThreadHeadResponse>> {
        let (core, thread_id) = (self.clone(), thread_id.to_owned());
        self.when_ready(move || async move {
            let runtime = core.load_runtime(&thread_id).await?;
            let head = core.require_head(&runtime)?;
            // The snapshot's own pieces (`snapshot_of`) with no copy of the window: the head reads only messages of `items`, which the read-time slimming
            // leaves untouched. `require_head` answers the head with the head-only state applied, as `snapshot_of` does.
            let mut read = {
                let state = runtime.state.borrow();
                let source = ThreadHeadSource {
                    head: &head,
                    turns: &state.turns,
                    items: &state.items,
                    pending: &state.pending,
                    seq: state.seq,
                    goal: state.goal.as_ref().and_then(Option::as_ref),
                };
                thread_head_of(source, &query)
            };
            // The live facts a busy account switch decides by (spec 2026-11-14 §3–§4), which no snapshot holds: a running compaction refuses it up front, and
            // on an adapter that continues goals by itself the Stop pauses an active goal the switch must resume.
            read.compacting = runtime.compacting.get() || !runtime.queued_turns.borrow().is_empty();
            read.goal_continues_across_turns = core
                .adapter(head.adapter)
                .and_then(|adapter| adapter.capabilities().goals.as_ref().map(|goals| goals.continues_across_turns))
                .unwrap_or(false);
            Ok(read)
        })
    }

    pub(crate) fn read_thread(
        self: &Rc<Self>,
        thread_id: &str,
        after_seq: Option<i64>,
        options: ThreadReadOptions,
    ) -> Promise<Result<ThreadReadResponse>> {
        let (core, thread_id) = (self.clone(), thread_id.to_owned());
        self.when_ready(move || async move {
            let runtime = core.load_runtime(&thread_id).await?;
            core.require_head(&runtime)?;
            if let Some(after_seq) = after_seq
                && let Some(events) = core.measure_replay(&runtime, after_seq).await?
            {
                let seq = runtime.state.borrow().seq;
                return Ok(ThreadReadResponse::Events { seq, events });
            }
            let snapshot = match options.window {
                Some(ThreadReadWindow::Recent) => core.recent_snapshot_of(&runtime).await?,
                None => core.snapshot_of(&runtime)?,
            };
            Ok(ThreadReadResponse::Snapshot { thread: Rc::new(with_on_demand_agent_rows(options, snapshot)) })
        })
    }

    pub(crate) fn agent_rows_frame(self: &Rc<Self>, thread_id: &str, agent_ids: &[String]) -> Option<AgentRowsFrame> {
        let runtime = self.runtime(thread_id).filter(|runtime| !runtime.deleted.get())?;
        let state = runtime.state.borrow();
        state.head.as_ref()?;
        // The snapshot's own projection of the window (§5.6), so the rows are exactly the ones a full snapshot at this sequence carries.
        Some(agent_rows_frame_of(AgentRowsFrameInput {
            items: &slim_items_for_read(&state.items),
            roster: &state.roster,
            seq: state.seq,
            agent_ids,
            // One stream line each, under the cap the stream paces frames by (`stream.rs`).
            max_bytes: Some(AGENT_ROWS_FRAME_MAX_BYTES),
        }))
    }

    /// Snapshot-or-replay is the SERVER's decision (§6.3): the slimmed events after `after_seq` when the range is within BOTH budgets, else `None` (a
    /// snapshot). A range holding the thread's creation or a revert, or an `after_seq` above the head, forces a snapshot too.
    pub(crate) async fn measure_replay(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, after_seq: i64) -> Result<Option<Vec<Rc<DomainEvent>>>> {
        let seq = runtime.state.borrow().seq;
        if after_seq < 0 || after_seq > seq {
            return Ok(None);
        }
        // Up to date (a reconnect after a blip with nothing new): nothing to read. Not for a thread whose log did not fold cleanly: its replay answers a
        // snapshot, as the read below would.
        if after_seq == seq && runtime.parse_error.is_none() {
            return Ok(Some(Vec::new()));
        }
        // `seq` is per thread and increments by one per event, so the head minus the cursor IS the row count. Checking it before the read keeps an oversized
        // range from being loaded just to be discarded.
        if seq - after_seq > AGENT_CHAT_REPLAY_MAX_EVENTS {
            return Ok(None);
        }
        // An oversized scan or a malformed line makes replay unavailable.
        let Some(tail) = self.store.read_tail(&runtime.id, after_seq).await?.filter(|tail| !tail.truncated) else {
            return Ok(None);
        };
        if tail.events.len() as i64 > AGENT_CHAT_REPLAY_MAX_EVENTS {
            return Ok(None);
        }
        let mut bytes = 0;
        let mut replay = Vec::with_capacity(tail.events.len());
        for event in &tail.events {
            if matches!(event.type_name(), "thread.created" | "thread.reverted") {
                // A recreated thread, or a revert truncation below `after_seq`.
                return Ok(None);
            }
            // R5-1: a replay is a READ, so §5.6 slimming applies to it exactly as it does to the snapshot and the live stream. Without it a reconnect ships
            // the full persisted payload and arrives with `truncated` unset, so the client can never offer "load full output" for a row it received on this
            // path.
            let slimmed = slim_activity_event(event);
            // Row count alone is not a bound: a handful of events with large tool payloads decode to far more than their number suggests. Measured on the
            // SLIMMED row, because the budget bounds what goes on the wire.
            bytes += rt::json::stringify(&*slimmed).len() as i64;
            if bytes > AGENT_CHAT_REPLAY_PAYLOAD_BUDGET_BYTES {
                return Ok(None);
            }
            replay.push(match slimmed {
                Cow::Borrowed(_) => event.clone(),
                Cow::Owned(slimmed) => Rc::new(slimmed),
            });
        }
        Ok(Some(replay))
    }

    pub(crate) fn mcp_app_request(self: &Rc<Self>, thread_id: &str, operation: McpAppOperation, body: Value) -> Promise<Result<Value>> {
        let (core, thread_id) = (self.clone(), thread_id.to_owned());
        self.when_ready(move || async move {
            let runtime = core.load_runtime(&thread_id).await?;
            let head = core.require_head(&runtime)?;
            let reader = core.clone();
            let deps = McpAppRequestDeps {
                thread_id: runtime.id.clone(),
                adapter: core.adapter(head.adapter),
                read_item: Rc::new(move |item_id| {
                    let reading = reader.read_item(&thread_id, item_id);
                    Box::pin(async move { reading.await })
                }),
            };
            let answer = run_mcp_app_request(&deps, operation, &body).await?;
            // A remembered secret never reaches an app through its own server's answer.
            Ok(match &core.options.secrets {
                Some(secrets) => secrets.mask_value(&runtime.id, answer),
                None => answer,
            })
        })
    }

    pub(crate) fn read_item(self: &Rc<Self>, thread_id: &str, item_id: &str) -> Promise<Result<Option<ThreadItem>>> {
        let (core, thread_id, item_id) = (self.clone(), thread_id.to_owned(), item_id.to_owned());
        self.when_ready(move || async move {
            let runtime = core.load_runtime(&thread_id).await?;
            core.require_head(&runtime)?;
            let in_fold = runtime.state.borrow().items.iter().find(|item| item.id() == item_id).cloned();
            // A message the resident fold still holds is answered from it: the fold merges a message's deltas exactly as the store's whole-log fold does (the
            // snapshot's own invariant: snapshot + tail folds to the whole log), and it slims nothing, only a read's activities are slimmed (§5.6).
            if let Some(ThreadItem::Message(_)) = &in_fold {
                return Ok(in_fold);
            }
            // Retention drops the oldest 500 activities from the fold, and a `tool.updated` row is persisted already slimmed while its `tool.completed`
            // carries the full payload, so the LOG, read backwards, is the authoritative answer, not the projection (§5.6). So is it for a message
            // retention dropped from the fold.
            if let Some(reading) = core.store.read_item(&thread_id, &item_id) {
                return reading.await;
            }
            if in_fold.is_some() {
                return Ok(in_fold);
            }
            let log = core.store.read_all(&thread_id).await?;
            Ok(log.events.iter().rev().find_map(|event| match &event.body {
                DomainEventBody::ThreadActivityAppended(payload) if payload.activity.id == item_id => {
                    Some(ThreadItem::Activity(payload.activity.clone()))
                }
                _ => None,
            }))
        })
    }

    pub(crate) fn read_tool_output(self: &Rc<Self>, thread_id: &str, item_id: &str) -> Promise<Result<Option<ThreadItemOutputResponse>>> {
        let (core, thread_id, item_id) = (self.clone(), thread_id.to_owned(), item_id.to_owned());
        self.when_ready(move || async move {
            let runtime = core.load_runtime(&thread_id).await?;
            core.require_head(&runtime)?;
            // The LOG, as for `read_item`: a call's streamed chunks are the rows the per-agent windows evict first, and the wire caps each one (§5.6).
            if let Some(reading) = core.store.read_tool_output(&thread_id, &item_id) {
                return reading.await;
            }
            Ok(join_tool_output(&core.store.read_all(&thread_id).await?.events, &item_id))
        })
    }

    pub(crate) fn read_tool_output_window(
        self: &Rc<Self>,
        thread_id: &str,
        item_id: &str,
        window: ThreadItemOutputWindowQuery,
    ) -> Promise<Result<Option<ThreadItemOutputWindowResponse>>> {
        let (core, thread_id, item_id) = (self.clone(), thread_id.to_owned(), item_id.to_owned());
        self.when_ready(move || async move {
            let runtime = core.load_runtime(&thread_id).await?;
            core.require_head(&runtime)?;
            // The store's cache extends the join by the log's tail alone; a store without one windows the whole join, the same bytes either way.
            if let Some(reading) = core.store.read_tool_output_window(&thread_id, &item_id, window) {
                return reading.await;
            }
            let joined = join_tool_output(&core.store.read_all(&thread_id).await?.events, &item_id);
            Ok(joined.map(|joined| tool_output_window(&joined, window)))
        })
    }

    pub(crate) fn read_turn_diff(
        self: &Rc<Self>,
        thread_id: &str,
        turn_count: i64,
        options: TurnDiffOptions,
    ) -> Promise<Result<Option<TurnDiffResponse>>> {
        let (core, thread_id) = (self.clone(), thread_id.to_owned());
        self.when_ready(move || async move {
            let runtime = core.load_runtime(&thread_id).await?;
            let head = core.require_head(&runtime)?;
            // A turn above the thread's highest checkpoint is a 404 rather than an empty result (§5.4).
            if turn_count > core.max_checkpoint_turn_count(&runtime) || turn_count < 0 {
                return Ok(None);
            }
            let from_turn_count = (turn_count - 1).max(0);
            let input = ReadTurnDiffInput {
                thread_id,
                cwd: head.cwd.clone(),
                from_turn_count,
                to_turn_count: turn_count,
                ignore_whitespace: Some(options.ignore_whitespace.unwrap_or(false)),
            };
            match core.checkpoints.read_turn_diff(input).await {
                Ok(diff) => Ok(Some(TurnDiffResponse { from_turn_count, to_turn_count: turn_count, diff })),
                // A range the checkpoints cannot serve is a 404, not a 500: the ref may have been pruned by a revert between the read and the request
                // (§5.4).
                Err(error) if error.is::<CheckpointTurnRangeError>() || error.is::<CheckpointRefUnavailableError>() => Ok(None),
                Err(error) => Err(error),
            }
        })
    }

    pub(crate) fn summary(self: &Rc<Self>, thread_id: &str) -> Option<AgentHostThreadSummary> {
        let runtime = self.runtime(thread_id)?;
        let head = self.head_of(&runtime)?;
        let goal = self.goal_summary_of(&runtime, &head);
        let background_liveness = self.liveness.liveness(thread_id);
        let usage_limits = self.live_usage_limits.borrow().get(thread_id).cloned();
        let state = runtime.state.borrow();
        let (pending, items, turns) = (&state.pending, state.items.as_slice(), state.turns.as_slice());
        let latest = turns.last();
        // The ids and labels the daemon's `agentChat.pending` needs (§6.4): the booleans say that something is pending, not which.
        let approvals = pending.approvals.iter().map(|approval| AgentHostPendingRequest {
            request_id: approval.request_id.clone(),
            kind: AgentHostPendingRequestKind::Approval,
            title: approval_title(approval),
        });
        let questions = pending.user_inputs.iter().map(|question| AgentHostPendingRequest {
            request_id: question.request_id.clone(),
            kind: AgentHostPendingRequestKind::Question,
            title: question_title(question),
        });
        let delegated = head.lineage.as_ref().is_some_and(|lineage| lineage.relation == ThreadLineageRelation::Delegate);
        Some(AgentHostThreadSummary {
            pending_requests: approvals.chain(questions).collect(),
            fields: AgentChatSessionSummaryFields {
                has_pending_approvals: Some(!pending.approvals.is_empty()),
                has_pending_user_input: Some(!pending.user_inputs.is_empty()),
                has_actionable_proposed_plan: Some(has_actionable_proposed_plan(&runtime)),
                background_liveness: Some(background_liveness),
                latest_turn: Some(latest.map(|latest| LatestTurnSummary {
                    turn_id: latest.turn_id.clone(),
                    state: latest.state,
                    started_at: latest.started_at.clone(),
                    completed_at: latest.completed_at.clone(),
                    origin: rt::Origin::new(),
                })),
                chat_session_status: Some(head.session.status),
                goal: Some(goal),
                // A delegated child's model and latest word, for its parent's strip: only a delegate's, so an ordinary chat's streaming text never moves
                // its summary.
                delegate_view: delegated.then(|| {
                    Some(DelegateView {
                        model: Some(head.model_selection.model.clone()),
                        preview: delegate_preview_of(items, turns),
                    })
                }),
            },
            // Forwarded so the daemon can carry it on `agentChat.turn` (§6.4) without a second read; absent until the fold stamps it.
            latest_turn_token_usage: latest.and_then(|latest| latest.token_usage.clone()),
            usage_limits: Some(usage_limits),
            // Usage-limit recovery: the limit the thread stopped on, if it still is.
            usage_limit: Some(usage_limit_notice_of(items, turns)),
            // Idle compaction: the prompt cache the latest completed turn left.
            idle_compaction: Some(idle_compaction_candidate_of(items, turns)),
        })
    }

    /// goals §4.7: the goal the summary shows; `None` without an unfinished one.
    pub(crate) fn goal_summary_of(self: &Rc<Self>, runtime: &Rc<ThreadRuntime>, head: &ThreadHead) -> Option<AgentChatGoalSummary> {
        // `continuing` says the provider will start the next turn by itself, which is what keeps a settled turn, and the gap across a deploy, from reading as
        // "finished" between two of those turns, for as long as that is still believable.
        let goal = runtime.state.borrow().goal.clone().flatten().filter(|goal| is_unfinished_goal(Some(goal)))?;
        Some(AgentChatGoalSummary {
            objective: goal.objective.clone(),
            status: goal.status,
            continuing: self.goal_continuing_now(runtime, head, self.adapter(head.adapter).as_ref()),
        })
    }

    pub(crate) fn thread_context(self: &Rc<Self>, thread_id: &str) -> Option<IngestionThreadContext> {
        let runtime = self.runtime(thread_id)?;
        let session = self.head_of(&runtime).map(|head| head.session.clone());
        Some(IngestionThreadContext { session, adapter: None, title_manual: runtime.title_manual.get() })
    }

    pub(crate) fn placeholder_checkpoint(self: &Rc<Self>, thread_id: &str, turn_id: &str) -> Option<PlaceholderCheckpoint> {
        let runtime = self.runtime(thread_id).filter(|runtime| !runtime.checkpoints_unavailable.get())?;
        // Only the session's running turn may open a placeholder.
        if self.current_session(&runtime).active_turn_id.as_deref() != Some(turn_id) {
            return None;
        }
        // A real checkpoint already covers this turn; §5.4 reuses its own count.
        if runtime.state.borrow().checkpoints.iter().any(|checkpoint| checkpoint.turn_id.as_deref() == Some(turn_id)) {
            return None;
        }
        // The running turn's own ordinal (§5.5): the count its completion checkpoint will take. The checkpoint-derived rule survives only for a turn the fold
        // cannot place.
        let ordinal = self.turn_ordinal_of(&runtime, Some(turn_id));
        Some(PlaceholderCheckpoint { turn_count: ordinal.unwrap_or_else(|| self.max_checkpoint_turn_count(&runtime) + 1) })
    }

    pub(crate) fn launch_config(self: &Rc<Self>, thread_id: &str) -> Option<Rc<ThreadLaunchConfig>> {
        let of = |runtime: Rc<ThreadRuntime>| runtime.launch.borrow().clone();
        self.runtime(thread_id).and_then(of).or_else(|| {
            let parent = self.foreign_parents.borrow().get(thread_id).cloned();
            parent.and_then(of)
        })
    }

    pub(crate) fn launch_config_for_cwd(self: &Rc<Self>, cwd: &str) -> Option<Rc<ThreadLaunchConfig>> {
        let mut best: Option<(Rc<ThreadLaunchConfig>, String)> = None;
        for runtime in self.all_runtimes() {
            let Some(head) = self.head_of(&runtime).filter(|_| !runtime.deleted.get()) else { continue };
            let Some(launch) = runtime.launch.borrow().clone() else { continue };
            if head.cwd != cwd && head.project_path != cwd {
                continue;
            }
            if best.as_ref().is_none_or(|(_, updated_at)| str16::compare(&head.updated_at, updated_at).is_gt()) {
                best = Some((launch, head.updated_at.clone()));
            }
        }
        best.map(|(launch, _)| launch)
    }

    pub(crate) fn adapter_for_thread(self: &Rc<Self>, thread_id: &str) -> Option<AgentAdapterId> {
        if let Some(head) = self.runtime(thread_id).and_then(|runtime| self.head_of(&runtime)) {
            return Some(head.adapter);
        }
        self.all_adapters().into_iter().find(|(_, adapter)| adapter.has_session(thread_id)).map(|(id, _)| id)
    }

    /// Keeps the thread's live usage reading for its summary. True when the event may move the provider snapshot: the thread runs on the daemon user's own
    /// login, or the event is no reading.
    pub(crate) fn record_live_usage_limits(self: &Rc<Self>, event: &RuntimeEvent) -> bool {
        let Some(reading) = event.as_account_rate_limits_updated() else {
            return true;
        };
        let Some(head) = self.runtime(&event.thread_id).and_then(|runtime| self.head_of(&runtime)) else {
            return true;
        };
        let observed_at = self.clock.now_iso();
        let mut all = self.live_usage_limits.borrow_mut();
        // A reading under another account replaces the windows rather than merging them: the previous account's numbers are not this one's.
        let previous = all.get(&event.thread_id).filter(|previous| previous.home == head.home && previous.account_id == head.account_id);
        let mut by_id: IndexMap<String, ProviderUsageWindow> =
            previous.into_iter().flat_map(|previous| &previous.windows).map(|window| (window.id.clone(), window.clone())).collect();
        for window in &reading.payload.limits.windows {
            let mut window = window.clone();
            if let Some(held) = by_id.get(&window.id) {
                window.resets_at = window.resets_at.or_else(|| held.resets_at.clone());
                window.window_duration_mins = window.window_duration_mins.or(held.window_duration_mins);
            }
            by_id.insert(window.id.clone(), window);
        }
        let limits = AgentHostThreadUsageLimits {
            observed_at,
            home: head.home,
            account_id: head.account_id.clone(),
            windows: by_id.into_values().collect(),
        };
        all.insert(event.thread_id.clone(), limits);
        // The provider snapshot describes the daemon user's own login (its probe runs there), so only a thread on that login may move its windows: a managed
        // account's numbers merged into it read as the system login's.
        head.home == AccountHomeKind::System
    }

    pub(crate) fn on_account_event(self: &Rc<Self>, event: &RuntimeEvent) {
        let Some(adapter_id) = self.adapter_for_thread(&event.thread_id) else {
            return;
        };
        // Two different facts arrive on this hook: a rate-limit window and an auth failure. `apply_usage_limits` ignores everything but the former, so the
        // latter needs its own sink or it is dropped on the floor and §7.7's toast never fires.
        if self.record_live_usage_limits(event) {
            self.snapshots.apply_usage_limits(adapter_id, event);
        }
        self.snapshots.apply_auth_status(adapter_id, event);
    }

    pub(crate) fn subscribe(self: &Rc<Self>, thread_id: &str, subscription: ThreadSubscription) -> Promise<Result<Subscription>> {
        // Through the gate like every other entry point: a stream that loaded a runtime before the gate opened would race the §3.3 reconcile for it.
        let (core, thread_id) = (self.clone(), thread_id.to_owned());
        self.when_ready(move || async move {
            let runtime = core.load_runtime(&thread_id).await?;
            let subscription = Rc::new(subscription);
            runtime.subscribers.borrow_mut().push(subscription.clone());
            if let Some(progress) = runtime.history_import.get()
                && let Some(told) = &subscription.on_history_import
            {
                told(progress);
            }
            Ok(Subscription::new(move || runtime.subscribers.borrow_mut().retain(|held| !Rc::ptr_eq(held, &subscription))))
        })
    }

    pub(crate) fn refresh_provider(
        self: &Rc<Self>,
        adapter_id: AgentAdapterId,
        input: ProviderRefreshInput,
    ) -> Promise<Result<RefreshProviderResponse>> {
        let core = self.clone();
        rt::spawn(async move {
            if let Some(refreshing) = core.snapshots.refresh_detailed(adapter_id, input.clone()) {
                let DetailedRefresh { snapshot, changed } = refreshing.await?;
                return Ok(RefreshProviderResponse { provider: ProviderSnapshot::clone(&snapshot), changed });
            }
            // An identical configuration short-circuits to the cached value, so a registry without the detailed call reports "changed" by identity.
            let before = core.snapshots.get(adapter_id);
            let provider = core.snapshots.refresh(adapter_id, input).await?;
            let changed = before.is_none_or(|before| !Rc::ptr_eq(&before, &provider));
            Ok(RefreshProviderResponse { provider: ProviderSnapshot::clone(&provider), changed })
        })
    }

    pub(crate) fn recycle_idle_open_code_servers(self: &Rc<Self>, pool_key: Option<&str>) -> Promise<Result<RecycleIdleServersResult>> {
        match self.adapter(AgentAdapterId::Opencode).filter(|adapter| adapter.methods().recycle_idle_servers) {
            Some(adapter) => adapter.recycle_idle_servers(pool_key),
            None => Promise::resolved(Ok(RecycleIdleServersResult::default())),
        }
    }

    pub(crate) fn note_session_tools_warning(self: &Rc<Self>, thread_id: &str, detail: &str) {
        let Some(runtime) = self.runtime(thread_id).filter(|runtime| runtime.state.borrow().head.is_some()) else {
            return;
        };
        // The activity tones have no "warning": `error` is the one a user does not scroll past.
        let input = ActivityInput {
            kind: "runtime.warning".to_owned(),
            tone: Some(ThreadActivityTone::Error),
            summary: "MCP server denial degraded".to_owned(),
            detail: Some(detail.to_owned()),
            ..Default::default()
        };
        let (writing, logger) = (self.append_activity(&runtime, input), self.logger.clone());
        rt::spawn(async move {
            if let Err(error) = writing.await {
                logger.warn("agent-host: could not record a session-tools warning", Some((&error).into()));
            }
        })
        .detach();
    }
}

/// The read's `agent_rows` step.
pub(crate) fn with_on_demand_agent_rows(read: ThreadReadOptions, snapshot: ThreadSnapshotPayload) -> ThreadSnapshotPayload {
    // The projection's last step, after slimming and after the turn trim: the read that did not opt in gets its snapshot byte for byte.
    match read.agent_rows {
        Some(AgentRowsMode::OnDemand) => omit_on_demand_agent_rows(snapshot),
        None => snapshot,
    }
}

/// 503 `INDEX_UNAVAILABLE`: no usable index.
pub(crate) fn index_unavailable() -> AgentChatCommandError {
    AgentChatCommandError::new(AgentChatErrorCode::IndexUnavailable, "Older history is not available on this host right now.")
}

/// 503 `INDEX_UNAVAILABLE`: the prompts could not be read now.
pub(crate) fn prompts_unreadable() -> AgentChatCommandError {
    AgentChatCommandError::new(AgentChatErrorCode::IndexUnavailable, "Prompt history is not available on this host right now.")
}

/// The window's rows as a read ships them (§5.6): activities projected and slimmed, messages as they are.
pub(crate) fn slim_items_for_read(items: &[ThreadItem]) -> Vec<ThreadItem> {
    let activities: Vec<_> = items.iter().filter_map(ThreadItem::as_activity).cloned().collect();
    // A subsequence of `activities`, in order and already slimmed.
    let mut kept = project_snapshot_activities(&activities).into_iter().peekable();
    let read = |item: &ThreadItem| match item {
        ThreadItem::Message(_) => Some(item.clone()),
        ThreadItem::Activity(activity) => kept.next_if(|kept| kept.id == activity.id).map(ThreadItem::Activity),
    };
    items.iter().filter_map(read).collect()
}

/// A pending approval's short label for the notification.
pub(crate) fn approval_title(approval: &PendingApproval) -> String {
    // A short, safe label: never the tool payload, which can be the repository.
    let title = match approval.request_kind {
        ProviderRequestKind::Command => "Run a command",
        ProviderRequestKind::FileRead => "Read a file",
        ProviderRequestKind::FileChange => "Change a file",
        ProviderRequestKind::McpElicitation => "Answer an MCP request",
        ProviderRequestKind::Permission => "Grant a permission",
        ProviderRequestKind::Unknown(_) => "Approve a request",
    };
    title.to_owned()
}

/// A pending question's short label for the notification.
pub(crate) fn question_title(question: &PendingUserInput) -> String {
    let first = question.questions.first();
    let text = first.and_then(|first| [&first.header, &first.question].into_iter().map(|text| str16::trim(text)).find(|text| !text.is_empty()));
    text.unwrap_or("Answer a question").to_owned()
}
