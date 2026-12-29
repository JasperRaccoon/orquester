//! Port of apps/daemon/src/agent-host/server/stream.ts
//!
//! Agent host: the thread event stream.
//!
//! Ported from T3 Code (MIT): `apps/server/src/ws.ts:2150-2300` (`subscribeThread`: attach the live tail **before** reading,
//! snapshot-or-replay decided server-side, the `synchronized` marker offered into the same buffer),
//! `apps/server/src/orchestration/LiveStreamBudget.ts` (overflow closes the stream with "resume from the last received sequence") and
//! `apps/server/src/orchestration/ThreadLiveEventCoalescer.ts:18-19,56-94,189-193` (the 50 ms window, the 512-row pending cap,
//! latest-per-stable-id, and a non-update frame flushing the run immediately).
//!
//! Differs from T3 in its carrier only: one chunked NDJSON HTTP response per open thread instead of an Effect-RPC WebSocket, so the
//! budget's charge is released on the socket's **drain** rather than on an RPC ACK.
use indexmap::IndexSet;
use orq_agent_host_ingestion_2::agent_host::ingestion::slim_activity_event;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AGENT_CHAT_HEARTBEAT_LINE, AGENT_CHAT_HEARTBEAT_MS, AGENT_CHAT_STREAM_BUFFER_LIMIT_BYTES, AGENT_ROWS_FRAME_MAX_BYTES, AgentChatErrorCode,
    AgentChatStreamErrorLine, AgentChatStreamFrame, AgentRowsFrame, DomainEvent, DomainEventBody, HistoryImportFrame, HistoryImportPhase,
    HistoryImportProgress,
};
use rt::events::Subscription;
use rt::http::ServerResponse;
use rt::time::{Timer, set_timeout};
use rt::{LocalBoxFuture, Result, json, str16};
use serde_json::Value;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

/// The budget overflow, written immediately before the close. Not an [`AgentChatStreamFrame`]: a client that does not know this
/// shape must skip it rather than fail to decode. It is the last line before the close, and the close itself is the signal.
const STREAM_OVERFLOW_MESSAGE: &str = "The live event buffer is full. Resume from the last received sequence.";

/// The most agents one stream holds asked-for but unwritten (`request_agent_rows`); a roster lists 100.
const AGENT_ROWS_QUEUE_LIMIT: usize = 1_024;

/// *T3: `ThreadLiveEventCoalescer.ts:18-19`.*
const COALESCE_WINDOW_MS: i64 = 50;
const MAX_PENDING_UPDATES: usize = 512;

/// What the coalescing reads of an activity row.
struct ActivityView<'a> {
    kind: &'a str,
    turn_id: &'a str,
    payload: &'a Value,
}

/// The event's activity; one whose row does not read as its type is judged by the raw payload, as TS does.
fn activity_of(event: &DomainEvent) -> Option<ActivityView<'_>> {
    match &event.body {
        DomainEventBody::ThreadActivityAppended(appended) => {
            let activity = &appended.activity;
            Some(ActivityView {
                kind: &activity.activity_kind,
                turn_id: activity.turn_id.as_deref().unwrap_or_default(),
                payload: &activity.payload,
            })
        }
        DomainEventBody::Unknown(unread) if unread.r#type == "thread.activity-appended" => {
            let activity = unread.payload.as_ref()?.get("activity")?;
            Some(ActivityView {
                kind: json::get_str(activity, &["activityKind"]).unwrap_or_default(),
                turn_id: json::get_str(activity, &["turnId"]).unwrap_or_default(),
                payload: activity.get("payload").unwrap_or(&Value::Null),
            })
        }
        _ => None,
    }
}

fn is_tool_updated(event: &DomainEvent) -> bool {
    activity_of(event).is_some_and(|activity| activity.kind == "tool.updated")
}

/// A tool call's stable id. Anonymous calls pass through: labels are not unique when tools execute in parallel.
fn stable_tool_call_identity(payload: &Value) -> Option<&str> {
    let id_at = |path: &[&str]| json::non_empty(json::get_str(payload, path).map(str16::trim));
    id_at(&["toolUseId"])
        .or_else(|| id_at(&["toolCallId"]))
        .or_else(|| id_at(&["data", "toolUseId"]))
        .or_else(|| id_at(&["data", "toolCallId"]))
}

/// Retain only the latest in-flight update per stable tool-call id in one run. Survivors keep sequence order.
///
/// *T3: `ThreadLiveEventCoalescer.ts:56-94`.*
fn coalesce_tool_updates(events: Vec<Rc<DomainEvent>>) -> Vec<Rc<DomainEvent>> {
    fn flush(pending: &mut Vec<Rc<DomainEvent>>, survivors: &mut Vec<Rc<DomainEvent>>) {
        let mut seen = HashSet::new();
        let mut latest = Vec::new();
        for event in pending.drain(..).rev() {
            let key = activity_of(&event)
                .and_then(|activity| Some((activity.turn_id.to_owned(), stable_tool_call_identity(activity.payload)?.to_owned())));
            if key.is_none_or(|key| seen.insert(key)) {
                latest.push(event);
            }
        }
        survivors.extend(latest.into_iter().rev());
    }
    let mut survivors = Vec::new();
    let mut pending = Vec::new();
    for event in events {
        if is_tool_updated(&event) {
            pending.push(event);
            continue;
        }
        // A non-update event closes the run immediately, keeping the boundary after the final update of that run.
        flush(&mut pending, &mut survivors);
        survivors.push(event);
    }
    flush(&mut pending, &mut survivors);
    survivors
}

/// The parts of an HTTP response the stream uses; [`ServerResponse`] is the real one, a test's double records the lines.
pub trait ThreadStreamResponse {
    fn set_status_code(&self, status: i64);
    /// `Err` when Node's `setHeader` throws (the headers are already sent).
    fn set_header(&self, name: &str, value: &str) -> Result<()>;
    fn flush_headers(&self);
    /// False: the chunk waits in the buffer, and `drain` will come.
    fn write(&self, chunk: &str) -> bool;
    fn end(&self);
    /// The client is gone, and `close` has been said.
    fn destroyed(&self) -> bool;
    /// `on("close")`.
    fn on_close(&self, listener: Rc<dyn Fn()>) -> Subscription;
    /// `once("drain")`.
    fn once_drain(&self, listener: Rc<dyn Fn()>) -> Subscription;
}
impl ThreadStreamResponse for ServerResponse {
    fn set_status_code(&self, status: i64) {
        ServerResponse::set_status_code(self, status);
    }
    fn set_header(&self, name: &str, value: &str) -> Result<()> {
        (**self).set_header(name, value).map(|_| ())
    }
    fn flush_headers(&self) {
        (**self).flush_headers();
    }
    fn write(&self, chunk: &str) -> bool {
        (**self).write(chunk)
    }
    fn end(&self) {
        (**self).end();
    }
    fn destroyed(&self) -> bool {
        (**self).destroyed()
    }
    fn on_close(&self, listener: Rc<dyn Fn()>) -> Subscription {
        (**self).on_close(move || listener())
    }
    fn once_drain(&self, listener: Rc<dyn Fn()>) -> Subscription {
        (**self).once_drain(move || listener())
    }
}

rt::string_enum! {
    /// Why a stream closed.
    pub enum ThreadStreamCloseReason { Client = "client", Budget = "budget", Host = "host" }
}

rt::string_enum! {
    /// [`ThreadStream::request_agent_rows`]' answer.
    pub enum AgentRowsOutcome {
        Ok = "ok",
        /// The stream is closed or was opened without the opt-in.
        Closed = "closed",
        /// The thread is no longer one the host can read (the stream closes too).
        Gone = "gone",
    }
}

/// Hears each batch of appended events.
pub type ThreadEventsListener = Rc<dyn Fn(&[Rc<DomainEvent>])>;
/// Hears a resumed conversation's replay progress (transient, unsequenced).
pub type HistoryImportListener = Rc<dyn Fn(HistoryImportProgress)>;
/// `(listener, on_history_import)`: the orchestrator's per-thread subscription. The answer's `off` is TS's unsubscribe.
pub type ThreadStreamSubscribe = Rc<dyn Fn(ThreadEventsListener, HistoryImportListener) -> LocalBoxFuture<'static, Result<Subscription>>>;
/// Reads the snapshot or the replay.
pub type ThreadStreamRead = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<Vec<AgentChatStreamFrame>>>>;

/// Builds the `agent-rows` frame of these agents. `None`: the thread is gone from this host.
pub type AgentRowsFrameBuilder = Rc<dyn Fn(&[String]) -> Option<AgentRowsFrame>>;

/// On-demand agent rows (`?agentRows=on-demand`): this stream's id, announced on its `synchronized` frame, and the frame a
/// `POST …/agent-rows` naming it writes, built SYNCHRONOUSLY from the fold as it stands when it is written, so every event at or below its
/// `seq` has already been offered here.
#[derive(Clone)]
pub struct ThreadStreamAgentRows {
    pub stream_id: String,
    pub frame: AgentRowsFrameBuilder,
}

/// What [`create_thread_stream`] is built from.
#[derive(Clone)]
pub struct ThreadStreamOptions {
    pub response: Rc<dyn ThreadStreamResponse>,
    pub host_instance_id: String,
    pub subscribe: ThreadStreamSubscribe,
    /// Runs **after** the live tail is attached: attaching afterwards loses every event published while the read is in flight.
    pub read: ThreadStreamRead,
    pub on_close: Option<Rc<dyn Fn(ThreadStreamCloseReason)>>,
    /// `None`: the stream announces no id and takes no request.
    pub agent_rows: Option<ThreadStreamAgentRows>,
}

/// One open `GET …/events` response.
///
/// Order is fixed and load-bearing: subscribe → buffer → read → emit the read's frames → push `synchronized` **through the same buffer** →
/// drain the buffer. Writing `synchronized` straight to the socket would tell the client it is caught up while frames are still queued.
///
/// The stream keeps itself alive from [`ThreadStream::start`] to its close, through the listeners and timers it left.
pub struct ThreadStream {
    options: ThreadStreamOptions,
    closed: Cell<bool>,
    unsubscribe: RefCell<Option<Subscription>>,
    /// The response's `close` and `drain` listeners, taken off at the close.
    on_response_close: RefCell<Option<Subscription>>,
    on_response_drain: RefCell<Option<Subscription>>,
    live: Cell<bool>,
    /// Events observed while the read was in flight, not yet emitted.
    pre_read_buffer: RefCell<Vec<Rc<DomainEvent>>>,
    /// The latest replay progress heard before going live; sent after `synchronized`.
    pre_read_import: Cell<Option<HistoryImportProgress>>,
    /// Tool updates waiting on the 50 ms coalescing window.
    pending_updates: RefCell<Vec<Rc<DomainEvent>>>,
    window: RefCell<Option<Timer>>,
    heartbeat: RefCell<Option<Timer>>,
    /// Bytes handed to the socket that have not drained yet.
    charged_bytes: Cell<i64>,
    /// Bytes written since the last `drain`. One listener is armed for the whole backlog rather than one per write: a slow client would
    /// otherwise collect a listener per un-flushed frame.
    pending_drain_bytes: Cell<i64>,
    drain_armed: Cell<bool>,
    /// Agents asked for whose frame is not written yet, in order of asking: before the stream is live, or while its undrained bytes are
    /// past the frame cap. Bounded: past it a request's agents are not taken, and the client asks again on its next stream.
    agent_rows_queue: RefCell<IndexSet<String>>,
}

/// A stream not started yet: nothing is written before [`ThreadStream::start`].
pub fn create_thread_stream(options: ThreadStreamOptions) -> Rc<ThreadStream> {
    Rc::new(ThreadStream {
        options,
        closed: Cell::new(false),
        unsubscribe: RefCell::default(),
        on_response_close: RefCell::default(),
        on_response_drain: RefCell::default(),
        live: Cell::new(false),
        pre_read_buffer: RefCell::default(),
        pre_read_import: Cell::new(None),
        pending_updates: RefCell::default(),
        window: RefCell::default(),
        heartbeat: RefCell::default(),
        charged_bytes: Cell::new(0),
        pending_drain_bytes: Cell::new(0),
        drain_armed: Cell::new(false),
        agent_rows_queue: RefCell::default(),
    })
}

impl ThreadStream {
    /// Attach the live tail, then read, then go live. Resolves when live (or closed). Fails when the subscription does.
    pub async fn start(self: &Rc<Self>) -> Result<()> {
        let response = &self.options.response;
        if response.destroyed() {
            // The client left before the stream started: the response's `close` is past, and no listener added here would hear it.
            self.close(ThreadStreamCloseReason::Client);
            return Ok(());
        }
        response.set_status_code(200);
        response.set_header("content-type", "application/x-ndjson; charset=utf-8")?;
        response.set_header("cache-control", "no-store")?;
        response.set_header("connection", "keep-alive")?;
        // Flush the headers so a client waiting on the first byte sees the stream open even before the read finishes.
        response.flush_headers();

        let this = self.clone();
        let listening = response.on_close(Rc::new(move || this.close(ThreadStreamCloseReason::Client)));
        self.on_response_close.replace(Some(listening));

        // Attach live delivery BEFORE reading either replay or snapshot state.
        let (live, imports) = (self.clone(), self.clone());
        let subscribing = (self.options.subscribe)(
            Rc::new(move |events| live.offer_live(events)),
            Rc::new(move |progress| imports.offer_history_import(progress)),
        );
        let attached = subscribing.await?;
        if self.closed.get() {
            // The client went away during the await, so `close()` already ran and found `unsubscribe` still empty. Detach here or the
            // subscriber stays in the thread's set for the life of the host and every event iterates it.
            attached.off();
            return Ok(());
        }
        self.unsubscribe.replace(Some(attached));

        let frames = match (self.options.read)().await {
            Ok(frames) => frames,
            Err(error) => {
                // The failure's code rides along: THREAD_NOT_FOUND tells a client to stop reconnecting to a thread this host does not
                // hold.
                let line = AgentChatStreamErrorLine {
                    code: error.code().and_then(AgentChatErrorCode::from_name),
                    message: error.message().to_owned(),
                };
                self.write_line(&json::stringify(&line), true);
                self.close(ThreadStreamCloseReason::Host);
                return Ok(());
            }
        };
        if self.closed.get() {
            return Ok(());
        }

        for frame in &frames {
            self.write_frame(frame, false);
        }

        // The heartbeat starts as soon as the headers are out: a very large snapshot can take longer than a proxy's idle timeout to write,
        // and the stream would be cut before it ever reached `synchronized`.
        self.arm_heartbeat();

        // Everything buffered during the read, then the marker, through the same path, so the client is never told it is caught up early.
        let mut buffered = self.pre_read_buffer.take();
        let highest = frames.iter().fold(0, |max, frame| match frame {
            AgentChatStreamFrame::Event { seq, .. } => max.max(*seq),
            AgentChatStreamFrame::Snapshot { thread } => max.max(thread.seq),
            _ => max,
        });
        // Events at or below what the read already carried are dropped here as well as on the client, so the overlapping windows are
        // safe.
        buffered.retain(|event| event.seq > highest);
        self.emit_events(coalesce_tool_updates(buffered));
        self.write_frame(
            &AgentChatStreamFrame::Synchronized {
                host_instance_id: self.options.host_instance_id.clone(),
                stream_id: self.stream_id().map(str::to_owned),
            },
            true,
        );
        self.live.set(true);
        // A replay still running is announced after the marker, which clears the client's view of it; one that ended meanwhile needs nothing.
        if let Some(progress) = self.pre_read_import.take().filter(|progress| progress.phase != HistoryImportPhase::Done) {
            self.write_frame(&HistoryImportFrame { progress }.into(), true);
        }
        // Asked for before the marker: every event the fold holds is out by now.
        self.pump_agent_rows();
        Ok(())
    }

    /// Close from the host side (shutdown); TS's default reason is `Host`. Idempotent.
    pub fn close(&self, reason: ThreadStreamCloseReason) {
        if self.closed.replace(true) {
            return;
        }
        for timer in [self.window.take(), self.heartbeat.take()].into_iter().flatten() {
            timer.clear();
        }
        for subscription in [self.unsubscribe.take(), self.on_response_close.take(), self.on_response_drain.take()].into_iter().flatten() {
            subscription.off();
        }
        self.options.response.end();
        if let Some(on_close) = &self.options.on_close {
            on_close(reason);
        }
    }
    pub fn closed(&self) -> bool {
        self.closed.get()
    }
    /// [`ThreadStreamOptions::agent_rows`]' id, or `None` for a stream without it.
    pub fn stream_id(&self) -> Option<&str> {
        self.options.agent_rows.as_ref().map(|agent_rows| agent_rows.stream_id.as_str())
    }
    /// Write the agents' [`AgentRowsFrame`]s into this stream, ONE PER AGENT, in order: each after the tool updates still in their coalescing
    /// window (committed first), from right after `synchronized` when the stream is not live yet, and the next one only while the stream's
    /// undrained bytes are under `AGENT_ROWS_FRAME_MAX_BYTES` (else at the socket's next `drain`), so no request ever trips the stream's
    /// budget.
    pub fn request_agent_rows(self: &Rc<Self>, agent_ids: &[String]) -> AgentRowsOutcome {
        if self.closed.get() || self.options.agent_rows.is_none() {
            return AgentRowsOutcome::Closed;
        }
        {
            let mut queue = self.agent_rows_queue.borrow_mut();
            for agent_id in agent_ids {
                if queue.len() >= AGENT_ROWS_QUEUE_LIMIT {
                    break;
                }
                queue.insert(agent_id.clone());
            }
        }
        self.pump_agent_rows()
    }

    /// `charge: false` is for the read's own frames (the snapshot or the replay): written whole and never counted. They are bounded by the
    /// thread itself, and one can be past the budget on its own (a subagent fleet's single turn); charging it closed the stream before its
    /// first row on every attempt, so the chat never loaded. The budget bounds the live backlog behind them.
    fn write_line(self: &Rc<Self>, line: &str, charge: bool) {
        if self.closed.get() {
            return;
        }
        let response = &self.options.response;
        if !charge {
            response.write(&format!("{line}\n"));
            return;
        }
        let bytes = line.len() as i64 + 1;
        self.charged_bytes.set(self.charged_bytes.get() + bytes);
        if self.charged_bytes.get() > AGENT_CHAT_STREAM_BUFFER_LIMIT_BYTES as i64 {
            // A slow client is cut and told to resume by cursor; it is never allowed to grow host memory.
            let overflow = AgentChatStreamErrorLine { code: None, message: STREAM_OVERFLOW_MESSAGE.to_owned() };
            response.write(&format!("{}\n", json::stringify(&overflow)));
            self.close(ThreadStreamCloseReason::Budget);
            return;
        }
        if response.write(&format!("{line}\n")) {
            // The charge is released only when the bytes have actually left the process: for a chunked response, when `write()` has drained.
            self.charged_bytes.set(self.charged_bytes.get() - bytes);
            return;
        }
        self.pending_drain_bytes.set(self.pending_drain_bytes.get() + bytes);
        if self.drain_armed.replace(true) {
            return;
        }
        let this = self.clone();
        let listening = response.once_drain(Rc::new(move || {
            this.drain_armed.set(false);
            this.on_response_drain.take();
            let released = this.pending_drain_bytes.replace(0);
            this.charged_bytes.set((this.charged_bytes.get() - released).max(0));
            // Room again: the next agent's frame, if any waits.
            this.pump_agent_rows();
        }));
        if self.closed.get() {
            listening.off();
        } else if self.drain_armed.get() {
            self.on_response_drain.replace(Some(listening));
        }
    }

    fn write_frame(self: &Rc<Self>, frame: &AgentChatStreamFrame, charge: bool) {
        self.write_line(&json::stringify(frame), charge);
    }

    fn emit_events(self: &Rc<Self>, events: Vec<Rc<DomainEvent>>) {
        for event in events {
            // The full payload is persisted, and slimming runs before anything goes on the wire. It happens HERE, before the line is
            // measured, so the per-stream byte budget is charged the wire size rather than the multi-MB persisted one; otherwise ordinary
            // tool output cuts a client on a slow link with "the live event buffer is full", and `payload.truncated` never reaches the UI,
            // so "load full output" can never appear. `read_item` stays unslimmed: it IS that fetch.
            let slimmed = match slim_activity_event(&event) {
                Cow::Borrowed(_) => None,
                Cow::Owned(slimmed) => Some(Rc::new(slimmed)),
            };
            let frame = AgentChatStreamFrame::Event { seq: event.seq, event: slimmed.unwrap_or(event) };
            self.write_frame(&frame, true);
        }
    }

    fn flush_pending(self: &Rc<Self>) {
        let window = self.window.take();
        if let Some(window) = window {
            window.clear();
        }
        let batch = self.pending_updates.take();
        if !batch.is_empty() {
            self.emit_events(coalesce_tool_updates(batch));
        }
    }

    fn offer_live(self: &Rc<Self>, events: &[Rc<DomainEvent>]) {
        if self.closed.get() {
            return;
        }
        if !self.live.get() {
            self.pre_read_buffer.borrow_mut().extend(events.iter().cloned());
            return;
        }
        for event in events {
            if !is_tool_updated(event) {
                self.flush_pending();
                self.emit_events(vec![event.clone()]);
                continue;
            }
            let waiting = {
                let mut pending = self.pending_updates.borrow_mut();
                pending.push(event.clone());
                pending.len()
            };
            if waiting == 1 {
                let this = self.clone();
                self.window.replace(Some(set_timeout(COALESCE_WINDOW_MS, move || {
                    this.window.take();
                    this.flush_pending();
                })));
            } else if waiting >= MAX_PENDING_UPDATES {
                self.flush_pending();
            }
        }
    }

    fn offer_history_import(self: &Rc<Self>, progress: HistoryImportProgress) {
        if self.closed.get() {
            return;
        }
        if !self.live.get() {
            self.pre_read_import.set(Some(progress));
            return;
        }
        // After any tool updates still in their window: they were committed first.
        self.flush_pending();
        self.write_frame(&HistoryImportFrame { progress }.into(), true);
    }

    fn arm_heartbeat(self: &Rc<Self>) {
        let this = self.clone();
        self.heartbeat.replace(Some(set_timeout(AGENT_CHAT_HEARTBEAT_MS, move || {
            if this.closed.get() {
                return;
            }
            this.write_line(AGENT_CHAT_HEARTBEAT_LINE, true);
            this.arm_heartbeat();
        })));
    }

    /// The frame goes through the same ordered path as the live tail: the tool updates waiting on their window were committed before the fold
    /// this frame reads, so they go first: a row they update must never land after the frame that already holds it, nor a frame's state be
    /// followed by an older update of it. Built here, in the same synchronous step that writes it.
    fn pump_agent_rows(self: &Rc<Self>) -> AgentRowsOutcome {
        let Some(agent_rows) = self.options.agent_rows.as_ref().filter(|_| !self.closed.get() && self.live.get()) else {
            return AgentRowsOutcome::Ok;
        };
        // Each frame is capped at the same size, so with this much undrained at most the stream holds two frames' worth beside its live
        // tail, far under its budget.
        while !self.closed.get() && self.charged_bytes.get() < AGENT_ROWS_FRAME_MAX_BYTES as i64 {
            let next = self.agent_rows_queue.borrow_mut().shift_remove_index(0);
            let Some(agent_id) = next else { break };
            self.flush_pending();
            let Some(frame) = (agent_rows.frame)(&[agent_id]) else {
                // The thread is gone from this host: the reconnect reads that and stops.
                self.close(ThreadStreamCloseReason::Host);
                return AgentRowsOutcome::Gone;
            };
            self.write_frame(&frame.into(), true);
        }
        AgentRowsOutcome::Ok
    }
}

#[cfg(test)]
#[path = "stream_test.rs"]
mod stream_test;
