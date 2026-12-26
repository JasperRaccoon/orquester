//! Port of apps/daemon/src/agent-host/server/stream.ts
//!
//! Agent host: the §6.3 thread event stream.
//!
//! Ported from T3 Code (MIT): `apps/server/src/ws.ts:2150-2300` (`subscribeThread`: attach the live tail **before** reading,
//! snapshot-or-replay decided server-side, the `synchronized` marker offered into the same buffer),
//! `apps/server/src/orchestration/LiveStreamBudget.ts` (overflow closes the stream with "resume from the last received sequence") and
//! `apps/server/src/orchestration/ThreadLiveEventCoalescer.ts:18-19,56-94,189-193` (the 50 ms window, the 512-row pending cap,
//! latest-per-stable-id, and a non-update frame flushing the run immediately).
//!
//! Differs from T3 in its carrier only: one chunked NDJSON HTTP response per open thread instead of an Effect-RPC WebSocket, so the
//! budget's charge is released on the socket's **drain** rather than on an RPC ACK.
use orq_api_agent_chat_13::api_pkg::agent_chat::{AgentChatStreamFrame, AgentRowsFrame, DomainEvent, HistoryImportProgress};
use rt::events::Subscription;
use rt::http::ServerResponse;
use rt::{LocalBoxFuture, Result};
use std::cell::Cell;
use std::rc::Rc;

/// The parts of an HTTP response the stream uses; [`ServerResponse`] is the real one, a test's double records the lines.
pub trait ThreadStreamResponse {
    fn set_status_code(&self, status: i64);
    /// `Err` when Node's `setHeader` throws (the headers are already sent).
    fn set_header(&self, name: &str, value: &str) -> Result<()>;
    fn flush_headers(&self);
    /// False: the chunk waits in the buffer, and `drain` will come.
    fn write(&self, chunk: &str) -> bool;
    fn end(&self);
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

/// On-demand agent rows (`?agentRows=on-demand`): this stream's id, announced on its `synchronized` frame, and the frame a
/// `POST …/agent-rows` naming it writes, built SYNCHRONOUSLY from the fold as it stands when it is written, so every event at or below its
/// `seq` has already been offered here.
#[derive(Clone)]
pub struct ThreadStreamAgentRows {
    pub stream_id: String,
    /// `None`: the thread is gone from this host.
    pub frame: Rc<dyn Fn(&[String]) -> Option<AgentRowsFrame>>,
}

/// What [`create_thread_stream`] is built from.
#[derive(Clone)]
pub struct ThreadStreamOptions {
    pub response: Rc<dyn ThreadStreamResponse>,
    pub host_instance_id: String,
    pub subscribe: ThreadStreamSubscribe,
    /// Runs **after** the live tail is attached: attaching afterwards loses every event published while the read is in flight (§6.3).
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
/// The buffers and timers of the stream's state sit beside these fields, in `Cell`s and `RefCell`s.
pub struct ThreadStream {
    options: ThreadStreamOptions,
    closed: Cell<bool>,
}

/// A stream not started yet: nothing is written before [`ThreadStream::start`].
pub fn create_thread_stream(options: ThreadStreamOptions) -> Rc<ThreadStream> {
    Rc::new(ThreadStream {
        options,
        closed: Cell::new(false),
    })
}

impl ThreadStream {
    /// Attach the live tail, then read, then go live. Resolves when live (or closed). Fails when the subscription does.
    pub async fn start(self: &Rc<Self>) -> Result<()> {
        todo!()
    }
    /// Close from the host side (shutdown); TS's default reason is `Host`. Idempotent.
    pub fn close(&self, reason: ThreadStreamCloseReason) {
        todo!()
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
        todo!()
    }
}
