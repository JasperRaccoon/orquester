//! Port of apps/daemon/src/agent-host/server/stream.test.ts
use super::*;
use orq_api_agent_chat_13::api_pkg::agent_chat::{
    AgentRowsFrameInput, ThreadActivityItem, ThreadFoldState, ThreadItem, ThreadMessageItem, ThreadMessageRole, ThreadSnapshotPayload,
    agent_rows_frame_of, apply_agent_rows, apply_domain_event, omit_on_demand_agent_rows, to_thread_snapshot,
};
use rt::Deferred;
use rt::promise::tick;
use rt::time::advance;
use serde_json::json;
use std::collections::BTreeSet;

const EPOCH: &str = "1970-01-01T00:00:00.000Z";
const MIB: usize = 1024 * 1024;

type Listener = Rc<dyn Fn()>;

#[derive(Default)]
struct FakeResponse {
    lines: RefCell<Vec<String>>,
    stalled: Cell<bool>,
    holding: Cell<bool>,
    drain_listener: RefCell<Option<Listener>>,
    close_listeners: RefCell<Vec<Listener>>,
    ended: Cell<bool>,
}
impl FakeResponse {
    /// Make the next `write` report backpressure instead of flushing.
    fn stall(&self) {
        self.stalled.set(true);
    }
    /// Every `write` reports backpressure until the next `drain()`.
    fn hold(&self) {
        self.holding.set(true);
    }
    fn drain(&self) {
        self.holding.set(false);
        let listener = self.drain_listener.borrow().clone();
        if let Some(listener) = listener {
            listener();
        }
        self.drain_listener.take();
    }
    fn close_from_client(&self) {
        let listeners = self.close_listeners.borrow().clone();
        for listener in listeners {
            listener();
        }
    }
    fn count(&self) -> usize {
        self.lines.borrow().len()
    }
    fn last(&self) -> String {
        self.lines.borrow().last().cloned().unwrap_or_default()
    }
    fn clear(&self) {
        self.lines.borrow_mut().clear();
    }
    /// Every frame written, the heartbeats apart.
    fn frames(&self) -> Vec<AgentChatStreamFrame> {
        let lines = self.lines.borrow();
        lines.iter().filter(|line| !line.starts_with(':')).map(|line| json::parse_as(line).unwrap()).collect()
    }
    fn kinds(&self) -> Vec<&'static str> {
        self.frames().iter().map(AgentChatStreamFrame::kind).collect()
    }
    /// The seq of each `event` frame; any other frame fails the test.
    fn seqs(&self) -> Vec<i64> {
        self.frames().iter().map(seq_of).collect()
    }
}
#[track_caller]
fn seq_of(frame: &AgentChatStreamFrame) -> i64 {
    match frame {
        AgentChatStreamFrame::Event { seq, .. } => *seq,
        other => panic!("not an event: {}", other.kind()),
    }
}
impl ThreadStreamResponse for FakeResponse {
    fn set_status_code(&self, _status: i64) {}
    fn set_header(&self, _name: &str, _value: &str) -> Result<()> {
        Ok(())
    }
    fn flush_headers(&self) {}
    fn write(&self, chunk: &str) -> bool {
        self.lines.borrow_mut().push(chunk.strip_suffix('\n').unwrap_or(chunk).to_owned());
        !self.holding.get() && !self.stalled.replace(false)
    }
    fn end(&self) {
        self.ended.set(true);
    }
    fn destroyed(&self) -> bool {
        false
    }
    fn on_close(&self, listener: Listener) -> Subscription {
        self.close_listeners.borrow_mut().push(listener);
        Subscription::new(|| {})
    }
    fn once_drain(&self, listener: Listener) -> Subscription {
        self.drain_listener.replace(Some(listener));
        Subscription::new(|| {})
    }
}

/// A stream over a fake response, and the listeners it subscribed.
struct Rig {
    fake: Rc<FakeResponse>,
    stream: Rc<ThreadStream>,
    tail: Rc<Tail>,
    closed: Rc<RefCell<Vec<ThreadStreamCloseReason>>>,
}

/// What the stream's `subscribe` was given.
#[derive(Default)]
struct Tail {
    events: RefCell<Option<ThreadEventsListener>>,
    imports: RefCell<Option<HistoryImportListener>>,
}
impl Tail {
    fn emit(&self, events: Vec<DomainEvent>) {
        let listener = self.events.borrow().clone();
        if let Some(listener) = listener {
            listener(&events.into_iter().map(Rc::new).collect::<Vec<_>>());
        }
    }
    fn progress(&self, phase: HistoryImportPhase, done: i64, total: Option<i64>) {
        let listener = self.imports.borrow().clone();
        if let Some(listener) = listener {
            listener(HistoryImportProgress { phase, done, total });
        }
    }
}

type Frames = Vec<AgentChatStreamFrame>;

impl Rig {
    /// `subscribed` runs inside `subscribe`; `read` is the stream's.
    fn new<F: Future<Output = Frames> + 'static>(
        subscribed: impl Fn(&Tail) + 'static,
        read: impl Fn(Rc<Tail>) -> F + 'static,
        agent_rows: Option<ThreadStreamAgentRows>,
    ) -> Self {
        let (fake, tail, closed) = (Rc::<FakeResponse>::default(), Rc::<Tail>::default(), Rc::<RefCell<Vec<_>>>::default());
        let (to, from, reasons) = (tail.clone(), tail.clone(), closed.clone());
        let stream = create_thread_stream(ThreadStreamOptions {
            response: fake.clone(),
            host_instance_id: "host-1".into(),
            subscribe: Rc::new(move |events, imports| {
                to.events.replace(Some(events));
                to.imports.replace(Some(imports));
                subscribed(&to);
                Box::pin(async { Ok(Subscription::new(|| {})) })
            }),
            read: Rc::new(move || {
                let reading = read(from.clone());
                Box::pin(async move { Ok(reading.await) })
            }),
            on_close: Some(Rc::new(move |reason| reasons.borrow_mut().push(reason))),
            agent_rows,
        });
        Self { fake, stream, tail, closed }
    }
    /// A started stream whose read answers `frames`.
    async fn started(frames: Frames, agent_rows: Option<ThreadStreamAgentRows>) -> Self {
        let rig = Self::new(|_| {}, move |_| std::future::ready(frames.clone()), agent_rows);
        rig.stream.start().await.unwrap();
        rig
    }
    fn starting(&self) -> rt::Promise<()> {
        let stream = self.stream.clone();
        rt::spawn(async move { stream.start().await.unwrap() })
    }
    fn close(&self) {
        self.stream.close(ThreadStreamCloseReason::Host);
    }
}

/// One stored line of thread `t1`; its payload must read as its type.
#[track_caller]
fn line_of(seq: i64, r#type: &str, payload: Value, occurred_at: &str) -> DomainEvent {
    let event: DomainEvent = json::from_value(json!({
        "seq": seq,
        "eventId": format!("e{seq}"),
        "threadId": "t1",
        "type": r#type,
        "payload": payload,
        "occurredAt": occurred_at,
        "commandId": null,
        "causationEventId": null,
        "metadata": {},
    }))
    .unwrap();
    assert!(!matches!(event.body, DomainEventBody::Unknown(_)), "{type} does not read");
    event
}

fn event(seq: i64) -> DomainEvent {
    let payload = json!({ "messageId": format!("m{seq}"), "role": "assistant", "text": "x", "streaming": false, "turnId": null });
    line_of(seq, "thread.message-sent", payload, EPOCH)
}
/// A streamed chunk of 1 MiB.
fn large_event(seq: i64) -> DomainEvent {
    let payload = json!({ "messageId": "large", "role": "assistant", "text": "x".repeat(MIB), "streaming": true, "turnId": null });
    line_of(seq, "thread.message-sent", payload, EPOCH)
}

fn tool_update(seq: i64, tool_use_id: Option<&str>, turn_id: &str) -> DomainEvent {
    let activity = json!({
        "kind": "activity",
        "id": format!("a{seq}"),
        "tone": "tool",
        "activityKind": "tool.updated",
        "summary": "running",
        "payload": tool_use_id.map_or(json!({}), |id| json!({ "toolUseId": id })),
        "turnId": turn_id,
        "createdAt": EPOCH,
        "updatedAt": EPOCH,
    });
    line_of(seq, "thread.activity-appended", json!({ "activity": activity }), EPOCH)
}

/// An empty thread's snapshot at `seq`.
fn snapshot(seq: i64) -> ThreadSnapshotPayload {
    let host = FoldHost::default();
    host.commit(vec![host.created()]);
    let mut snapshot = host.snapshot();
    snapshot.head.seq = seq;
    snapshot.seq = seq;
    snapshot
}
fn snapshot_frame(thread: ThreadSnapshotPayload) -> AgentChatStreamFrame {
    AgentChatStreamFrame::Snapshot { thread: Rc::new(thread) }
}

// thread stream — the live tail is attached before the read

/// loses no event published while the read is in flight, and duplicates none
#[rt::test(paused)]
async fn loses_no_event_published_while_the_read_is_in_flight_and_duplicates_none() {
    let gate = Deferred::new();
    let opened = gate.promise();
    let read = move |tail: Rc<Tail>| {
        let opened = opened.clone();
        async move {
            tail.emit(vec![event(4)]);
            opened.await;
            vec![snapshot_frame(snapshot(5))]
        }
    };
    let rig = Rig::new(|_| {}, read, None);
    let started = rig.starting();
    tick().await;
    // Two more events land while the read is still parked.
    rig.tail.emit(vec![event(6)]);
    gate.resolve(());
    started.await;

    let frames = rig.fake.frames();
    assert_eq!(frames[0].kind(), "snapshot");
    // seq 4 is already inside the snapshot (seq 5) and is dropped; seq 6 is not.
    let [_, between @ .., last] = frames.as_slice() else { panic!("no frames") };
    assert_eq!(between.iter().map(seq_of).collect::<Vec<_>>(), [6]);
    // A restarted host is not a reconnect.
    assert_eq!(*last, AgentChatStreamFrame::Synchronized { host_instance_id: "host-1".into(), stream_id: None });
    rig.close();
}

/// pushes `synchronized` after everything buffered, never straight to the socket
#[rt::test(paused)]
async fn pushes_synchronized_after_everything_buffered_never_straight_to_the_socket() {
    let read = |tail: Rc<Tail>| async move {
        tail.emit(vec![event(2), event(3)]);
        vec![AgentChatStreamFrame::Event { seq: 1, event: Rc::new(event(1)) }]
    };
    let rig = Rig::new(|_| {}, read, None);
    rig.stream.start().await.unwrap();
    let frames = rig.fake.frames();
    let [events @ .., last] = frames.as_slice() else { panic!("no frames") };
    assert_eq!(events.iter().map(seq_of).collect::<Vec<_>>(), [1, 2, 3]);
    assert_eq!(last.kind(), "synchronized");
    rig.close();
}

// thread stream — live delivery

/// coalesces live tool updates on the 50 ms window and flushes on any other frame
#[rt::test(paused)]
async fn coalesces_live_tool_updates_on_the_50_ms_window_and_flushes_on_any_other_frame() {
    let Rig { fake, stream, tail, .. } = Rig::started(Vec::new(), None).await;
    fake.clear();

    tail.emit(vec![tool_update(10, Some("tool-a"), "turn-1")]);
    tail.emit(vec![tool_update(11, Some("tool-a"), "turn-1")]);
    assert_eq!(fake.count(), 0, "updates wait on the window");
    advance(50).await;
    assert_eq!(fake.seqs(), [11]);

    fake.clear();
    tail.emit(vec![tool_update(12, Some("tool-a"), "turn-1")]);
    tail.emit(vec![event(13)]);
    assert_eq!(fake.seqs(), [12, 13], "a non-update frame flushes the run immediately");
    fake.clear();
    tail.emit(vec![
        tool_update(14, None, "turn-1"),
        tool_update(15, None, "turn-1"),
        tool_update(16, Some("same"), "turn-1"),
        tool_update(17, Some("same"), "turn-2"),
    ]);
    advance(50).await;
    assert_eq!(fake.seqs(), [14, 15, 16, 17]);
    stream.close(ThreadStreamCloseReason::Host);
}

/// sends `:hb` on the heartbeat interval
#[rt::test(paused)]
async fn sends_hb_on_the_heartbeat_interval() {
    let rig = Rig::started(Vec::new(), None).await;
    let beats = || rig.fake.lines.borrow().iter().filter(|line| *line == ":hb").count();
    assert_eq!(beats(), 0);
    advance(15_000).await;
    assert_eq!(rig.fake.last(), ":hb");
    advance(15_000).await;
    assert_eq!(beats(), 2);
    rig.close();
}

/// closes the stream when the undrained write buffer passes its budget
#[rt::test(paused)]
async fn closes_the_stream_when_the_undrained_write_buffer_passes_its_budget() {
    let rig = Rig::started(Vec::new(), None).await;
    // Every write stalls, so nothing is ever released from the charge.
    for index in 0..20 {
        if rig.stream.closed() {
            break;
        }
        rig.fake.stall();
        rig.tail.emit(vec![large_event(100 + index)]);
    }
    assert!(rig.stream.closed());
    assert_eq!(*rig.closed.borrow(), [ThreadStreamCloseReason::Budget]);
    let last: Value = json::parse_as(&rig.fake.last()).unwrap();
    assert_eq!(last["kind"], "error");
    assert!(rig.fake.ended.get());
}

/// writes a snapshot larger than the budget whole: the budget bounds the live backlog, not the read
#[rt::test(paused)]
async fn writes_a_snapshot_larger_than_the_budget_whole() {
    // A subagent fleet's single turn: its snapshot alone is past the 8 MiB budget.
    let mut large = snapshot(1);
    let text = "x".repeat(8 * MIB + 1024);
    large.items = vec![ThreadItem::Message(Rc::new(ThreadMessageItem::new("large", ThreadMessageRole::Assistant, text, EPOCH)))];
    let frame = snapshot_frame(large);
    let read = frame.clone();
    let rig = Rig::new(|_| {}, move |_| std::future::ready(vec![read.clone()]), None);
    // The socket takes nothing in while the snapshot is still going out.
    rig.fake.hold();
    rig.stream.start().await.unwrap();
    rig.tail.emit(vec![event(2)]);
    assert_eq!(*rig.closed.borrow(), [], "never cut for its own snapshot");
    assert!(rig.fake.frames()[0] == frame);
    assert_eq!(rig.fake.kinds(), ["snapshot", "synchronized", "event"]);
    // Live frames behind it are still charged: a backlog past the budget is cut as before.
    for index in 0..20 {
        if rig.stream.closed() {
            break;
        }
        rig.tail.emit(vec![large_event(3 + index)]);
    }
    assert_eq!(*rig.closed.borrow(), [ThreadStreamCloseReason::Budget]);
}

/// releases the charge once the socket drains
#[rt::test(paused)]
async fn releases_the_charge_once_the_socket_drains() {
    let rig = Rig::started(Vec::new(), None).await;
    for index in 0..20 {
        rig.fake.stall();
        rig.tail.emit(vec![large_event(200 + index)]);
        rig.fake.drain();
    }
    assert!(!rig.stream.closed(), "a client that keeps up is never cut");
    rig.close();
}

/// stops writing once the client disconnects
#[rt::test(paused)]
async fn stops_writing_once_the_client_disconnects() {
    let rig = Rig::started(Vec::new(), None).await;
    rig.fake.close_from_client();
    let before = rig.fake.count();
    rig.tail.emit(vec![event(42)]);
    assert_eq!(rig.fake.count(), before);
    assert_eq!(*rig.closed.borrow(), [ThreadStreamCloseReason::Client]);
    advance(30_000).await;
    assert_eq!(rig.fake.count(), before, "heartbeats stop after disconnect");
}

// thread stream — history replay progress

/// announces a replay still running after `synchronized`, then every change live
#[rt::test(paused)]
async fn announces_a_replay_still_running_after_synchronized_then_every_change_live() {
    let read = |tail: Rc<Tail>| async move {
        tail.progress(HistoryImportPhase::Importing, 100, Some(400));
        vec![snapshot_frame(snapshot(1))]
    };
    // The orchestrator tells a new subscriber where a running replay is.
    let rig = Rig::new(|tail| tail.progress(HistoryImportPhase::Reading, 0, None), read, None);
    rig.stream.start().await.unwrap();
    rig.tail.progress(HistoryImportPhase::Done, 400, Some(400));

    assert_eq!(rig.fake.kinds(), ["snapshot", "synchronized", "history-import", "history-import"]);
    let progress: Vec<_> = rig
        .fake
        .frames()
        .into_iter()
        .filter_map(|frame| match frame {
            AgentChatStreamFrame::HistoryImport(HistoryImportFrame { progress }) => Some(progress),
            _ => None,
        })
        .collect();
    let importing = HistoryImportProgress { phase: HistoryImportPhase::Importing, done: 100, total: Some(400) };
    assert_eq!(progress[0], importing, "only the latest");
    assert_eq!(progress[1].phase, HistoryImportPhase::Done);
    rig.close();
}

/// says nothing about a replay that ended before the stream went live
#[rt::test(paused)]
async fn says_nothing_about_a_replay_that_ended_before_the_stream_went_live() {
    let subscribed = |tail: &Tail| {
        tail.progress(HistoryImportPhase::Reading, 0, None);
        tail.progress(HistoryImportPhase::Done, 0, Some(0));
    };
    let rig = Rig::new(subscribed, |_| async { vec![snapshot_frame(snapshot(1))] }, None);
    rig.stream.start().await.unwrap();
    assert_eq!(rig.fake.kinds(), ["snapshot", "synchronized"]);
    rig.close();
}

// On-demand agent rows: the frame rides the stream in order

/// A tiny host: a real fold, applied and then published in one step, as `commit` does.
#[derive(Default)]
struct FoldHost {
    seq: Cell<i64>,
    state: RefCell<ThreadFoldState>,
    listener: RefCell<Option<ThreadEventsListener>>,
}
impl FoldHost {
    fn at(n: i64) -> String {
        rt::date::iso(rt::date::utc(2026, 0, 1, 0, 0, 0, 0) + n * 1000)
    }
    fn build(&self, r#type: &str, payload: Value) -> DomainEvent {
        let seq = self.seq.get() + 1;
        self.seq.set(seq);
        line_of(seq, r#type, payload, &Self::at(seq))
    }
    fn commit(&self, events: Vec<DomainEvent>) {
        for event in &events {
            let state = self.state.take();
            self.state.replace(apply_domain_event(state, event));
        }
        let listener = self.listener.borrow().clone();
        if let Some(listener) = listener {
            listener(&events.into_iter().map(Rc::new).collect::<Vec<_>>());
        }
    }
    fn created(&self) -> DomainEvent {
        let payload = json!({
            "projectPath": "/w/p",
            "cwd": "/w/p",
            "title": "t",
            "adapter": "claude",
            "refId": "claude",
            "accountId": "acc-1",
            "home": "account",
            "modelSelection": { "model": "sonnet" },
            "runtimeMode": "approval-required",
        });
        self.build("thread.created", payload)
    }
    fn running(&self) -> DomainEvent {
        self.build("thread.session-set", json!({ "session": { "status": "running", "activeTurnId": "turn-1" } }))
    }
    fn row(&self, activity_kind: &str, payload: Value, id: &str, agent_id: Option<&str>) -> DomainEvent {
        let at = Self::at(self.seq.get() + 1);
        let mut activity = json!({
            "kind": "activity",
            "id": id,
            "tone": "tool",
            "activityKind": activity_kind,
            "summary": activity_kind,
            "payload": payload,
            "turnId": "turn-1",
            "createdAt": at,
            "updatedAt": at,
        });
        if let Some(agent_id) = agent_id {
            activity["agentId"] = agent_id.into();
        }
        self.build("thread.activity-appended", json!({ "activity": activity }))
    }
    fn words(&self, message_id: &str, text: &str, agent_id: &str, streaming: bool) -> DomainEvent {
        let payload =
            json!({ "messageId": message_id, "role": "assistant", "text": text, "streaming": streaming, "turnId": "turn-1", "agentId": agent_id });
        self.build("thread.message-sent", payload)
    }
    fn snapshot(&self) -> ThreadSnapshotPayload {
        to_thread_snapshot(&self.state.borrow()).unwrap()
    }
    fn items(&self) -> Rc<Vec<ThreadItem>> {
        self.state.borrow().items.clone()
    }
    fn frame(&self, agent_ids: &[String], max_bytes: Option<usize>) -> AgentRowsFrame {
        let state = self.state.borrow();
        agent_rows_frame_of(AgentRowsFrameInput { items: &state.items, roster: &state.roster, seq: state.seq, agent_ids, max_bytes })
    }
}

fn ids(agent_ids: &[&str]) -> Vec<String> {
    agent_ids.iter().map(|id| (*id).to_owned()).collect()
}

/// `agentRows: { streamId: "s-1", frame }`.
fn on_demand(frame: impl Fn(&[String]) -> Option<AgentRowsFrame> + 'static) -> Option<ThreadStreamAgentRows> {
    Some(ThreadStreamAgentRows { stream_id: "s-1".into(), frame: Rc::new(frame) })
}

/// A stream over `host` that omits on-demand rows and serves them; its read waits for `gate` once it has read.
fn over(host: &Rc<FoldHost>, gate: rt::Promise<()>) -> Rig {
    let (read_from, rows) = (host.clone(), host.clone());
    let read = move |_| {
        let (frame, gate) = (snapshot_frame(omit_on_demand_agent_rows(read_from.snapshot())), gate.clone());
        async move {
            gate.await;
            vec![frame]
        }
    };
    let publisher = host.clone();
    let subscribed = move |tail: &Tail| {
        publisher.listener.replace(tail.events.borrow().clone());
    };
    Rig::new(subscribed, read, on_demand(move |agent_ids| Some(rows.frame(agent_ids, None))))
}

struct Client {
    fold: ThreadFoldState,
    omitted: BTreeSet<String>,
    frames: Frames,
}

/// The client side: frames applied in wire order, as the reducer does.
fn client_of(fake: &FakeResponse) -> Client {
    let mut fold = ThreadFoldState::default();
    let mut omitted = BTreeSet::new();
    let frames = fake.frames();
    for frame in &frames {
        match frame {
            AgentChatStreamFrame::Snapshot { thread } => {
                let activities: Vec<Rc<ThreadActivityItem>> = thread
                    .items
                    .iter()
                    .filter_map(|item| match item {
                        ThreadItem::Activity(activity) => Some(activity.clone()),
                        ThreadItem::Message(_) => None,
                    })
                    .collect();
                fold = ThreadFoldState {
                    head: Some(Rc::new(thread.head.clone())),
                    items: Rc::new(thread.items.clone()),
                    activities: Rc::new(activities),
                    turns: Rc::new(thread.turns.clone()),
                    roster: Rc::new(thread.roster.clone()),
                    pending: Rc::new(thread.pending.clone()),
                    seq: thread.seq,
                    ..ThreadFoldState::default()
                };
                omitted.extend(thread.omitted_agent_ids.iter().flatten().cloned());
            }
            AgentChatStreamFrame::Event { event, .. } => fold = apply_domain_event(fold, event),
            AgentChatStreamFrame::AgentRows(rows) => {
                assert_eq!(rows.seq, fold.seq, "the frame lands at exactly the position the client applied");
                fold = apply_agent_rows(fold, rows);
                for id in &rows.agent_ids {
                    omitted.remove(id);
                }
            }
            _ => {}
        }
    }
    Client { fold, omitted, frames }
}

fn own_rows(items: &[ThreadItem], agent_id: &str) -> Vec<ThreadItem> {
    items.iter().filter(|item| item.agent_id() == Some(agent_id)).cloned().collect()
}

fn activity_id_of(frame: &AgentChatStreamFrame) -> Option<&str> {
    let AgentChatStreamFrame::Event { event, .. } = frame else { return None };
    match &event.body {
        DomainEventBody::ThreadActivityAppended(appended) => Some(&appended.activity.id),
        _ => None,
    }
}

// thread stream — on-demand agent rows

/// announces its id on `synchronized`, and a stream without the opt-in takes no request
#[rt::test(paused)]
async fn announces_its_id_on_synchronized_and_a_stream_without_the_opt_in_takes_no_request() {
    let without = Rig::started(vec![snapshot_frame(snapshot(1))], None).await;
    let last: Value = json::parse_as(&without.fake.last()).unwrap();
    assert_eq!(last, json!({ "kind": "synchronized", "hostInstanceId": "host-1" }));
    assert_eq!(without.stream.stream_id(), None);
    assert_eq!(without.stream.request_agent_rows(&ids(&["a"])), AgentRowsOutcome::Closed);
    without.close();

    let rig = Rig::started(vec![snapshot_frame(snapshot(1))], on_demand(|_| None)).await;
    let last: Value = json::parse_as(&rig.fake.last()).unwrap();
    assert_eq!(last, json!({ "kind": "synchronized", "hostInstanceId": "host-1", "streamId": "s-1" }));
    assert_eq!(rig.stream.stream_id(), Some("s-1"));
    rig.close();
    assert_eq!(rig.stream.request_agent_rows(&ids(&["a"])), AgentRowsOutcome::Closed, "a closed stream takes none");
}

/// an agent message streaming while the request lands ends up whole, with no delta twice
#[rt::test(paused)]
async fn an_agent_message_streaming_while_the_request_lands_ends_up_whole_with_no_delta_twice() {
    let host = Rc::new(FoldHost::default());
    // A settled agent `a` with a call and words; the snapshot leaves them out.
    host.commit(vec![
        host.created(),
        host.running(),
        host.row("task.started", json!({ "taskId": "a", "agentKind": "agent", "title": "A" }), "a-launch", None),
        host.row("tool.started", json!({ "toolUseId": "a1", "title": "Bash" }), "a1-start", Some("a")),
        host.row("tool.completed", json!({ "toolUseId": "a1", "title": "Bash" }), "a1-done", Some("a")),
        host.words("aw1", "first words", "a", false),
        host.row("task.completed", json!({ "taskId": "a", "agentKind": "agent", "status": "completed" }), "a-end", None),
    ]);
    let rig = over(&host, rt::Promise::resolved(()));
    rig.stream.start().await.unwrap();
    assert_eq!(client_of(&rig.fake).omitted, BTreeSet::from(["a".to_owned()]));

    // The agent is resumed: a new message streams, a call's update waits on the coalescing window…
    host.commit(vec![host.row("task.started", json!({ "taskId": "a", "agentKind": "agent", "title": "A" }), "a-relaunch", None)]);
    host.commit(vec![host.words("aw2", "Hel", "a", true)]);
    host.commit(vec![host.row("tool.updated", json!({ "toolUseId": "a2", "title": "Bash" }), "a2-update", Some("a"))]);
    // …and the client's request lands mid-message.
    assert_eq!(rig.stream.request_agent_rows(&ids(&["a"])), AgentRowsOutcome::Ok);
    host.commit(vec![host.words("aw2", "lo", "a", true)]);
    host.commit(vec![host.words("aw2", " world", "a", true)]);
    // The close: empty text keeps what streamed.
    host.commit(vec![host.words("aw2", "", "a", false)]);
    advance(50).await;

    let client = client_of(&rig.fake);
    let position = |kind: &str| client.frames.iter().position(|frame| frame.kind() == kind).unwrap();
    let rows_at = position("agent-rows");
    assert!(rows_at > position("synchronized"));
    // The update in its window was committed before the frame's fold: it went first.
    let update_at = client.frames.iter().position(|frame| activity_id_of(frame) == Some("a2-update"));
    assert!(update_at.is_some_and(|at| at < rows_at), "flushed ahead of the frame");
    assert_eq!(client.omitted, BTreeSet::new());
    let words: Vec<_> = client.fold.items.iter().filter(|item| item.id() == "aw2").collect();
    let [ThreadItem::Message(message)] = words.as_slice() else { panic!("one message") };
    assert_eq!(message.text, "Hello world", "every delta exactly once");
    // The agent's rows are exactly the host's, and so is the whole window.
    assert_eq!(own_rows(&client.fold.items, "a"), own_rows(&host.items(), "a"));
    let row_ids = |items: &[ThreadItem]| items.iter().map(|item| item.id().to_owned()).collect::<Vec<_>>();
    assert_eq!(row_ids(&client.fold.items), row_ids(&host.items()));
    rig.close();
}

/// a request before the stream is live is written right after `synchronized`, every buffered event before it
#[rt::test(paused)]
async fn a_request_before_the_stream_is_live_is_written_right_after_synchronized() {
    let host = Rc::new(FoldHost::default());
    host.commit(vec![
        host.created(),
        host.running(),
        host.row("task.started", json!({ "taskId": "a", "agentKind": "agent" }), "a-launch", None),
        host.row("tool.started", json!({ "toolUseId": "a1" }), "a1-start", Some("a")),
        host.row("task.completed", json!({ "taskId": "a", "agentKind": "agent", "status": "completed" }), "a-end", None),
    ]);
    let gate = Deferred::new();
    let rig = over(&host, gate.promise());
    let started = rig.starting();
    tick().await;
    // A row lands while the read is out, and a request is already in.
    host.commit(vec![host.row("tool.output", json!({ "toolUseId": "a1", "delta": "late" }), "a1-out", Some("a"))]);
    assert_eq!(rig.stream.request_agent_rows(&ids(&["a"])), AgentRowsOutcome::Ok);
    gate.resolve(());
    started.await;
    let client = client_of(&rig.fake);
    assert_eq!(rig.fake.kinds(), ["snapshot", "event", "synchronized", "agent-rows"]);
    assert_eq!(own_rows(&client.fold.items, "a"), own_rows(&host.items(), "a"));
    rig.close();
}

// thread stream — on-demand agent rows are paced under the budget

/// A host whose agents each own one row of `bytes` characters, settled.
fn big_agents(count: usize, bytes: usize) -> Rc<FoldHost> {
    let host = Rc::new(FoldHost::default());
    host.commit(vec![host.created(), host.running()]);
    for n in 0..count {
        let agent = format!("a{n}");
        host.commit(vec![
            host.row("task.started", json!({ "taskId": agent, "agentKind": "agent" }), &format!("a{n}-launch"), None),
            host.row(
                "tool.completed",
                json!({ "toolUseId": format!("c{n}"), "output": "x".repeat(bytes) }),
                &format!("a{n}-row"),
                Some(&agent),
            ),
            host.row(
                "task.completed",
                json!({ "taskId": agent, "agentKind": "agent", "status": "completed" }),
                &format!("a{n}-end"),
                None,
            ),
        ]);
    }
    host
}

/// writes one frame per agent, the next only once the socket drained under the cap, and never trips the budget
#[rt::test(paused)]
async fn writes_one_frame_per_agent_the_next_only_once_the_socket_drained_under_the_cap() {
    let host = big_agents(6, 1_500_000);
    let rig = over(&host, rt::Promise::resolved(()));
    rig.stream.start().await.unwrap();
    let written = || -> Vec<Vec<String>> {
        let frames = rig.fake.frames().into_iter();
        frames
            .filter_map(|frame| match frame {
                AgentChatStreamFrame::AgentRows(rows) => Some(rows.agent_ids),
                _ => None,
            })
            .collect()
    };
    // A slow phone: nothing drains until it says so. Six agents of 1.5 MB are 9 MB in all.
    rig.fake.hold();
    let asked = ids(&["a0", "a1", "a2", "a3", "a4", "a5", "a0"]);
    assert_eq!(rig.stream.request_agent_rows(&asked), AgentRowsOutcome::Ok);
    assert_eq!(written(), [["a0"], ["a1"]], "two frames' worth undrained, then it waits");
    for _ in 0..3 {
        rig.fake.drain();
    }
    assert_eq!(written(), [["a0"], ["a1"], ["a2"], ["a3"], ["a4"], ["a5"]]);
    assert_eq!(*rig.closed.borrow(), [], "never cut for its budget");
    rig.close();
}

/// an agent whose rows pass the frame cap gets its newest rows, marked truncated
#[rt::test(paused)]
async fn an_agent_whose_rows_pass_the_frame_cap_gets_its_newest_rows_marked_truncated() {
    let host = FoldHost::default();
    host.commit(vec![
        host.created(),
        host.running(),
        host.row("task.started", json!({ "taskId": "a", "agentKind": "agent" }), "a-launch", None),
    ]);
    for n in 0..3 {
        let payload = json!({ "toolUseId": format!("c{n}"), "output": "x".repeat(900_000) });
        host.commit(vec![host.row("tool.completed", payload, &format!("a-row-{n}"), Some("a"))]);
    }
    host.commit(vec![host.row("task.completed", json!({ "taskId": "a", "agentKind": "agent", "status": "completed" }), "a-end", None)]);
    let frame = host.frame(&ids(&["a"]), Some(2 * MIB));
    assert!(frame.truncated);
    assert_eq!(frame.items.iter().map(ThreadItem::id).collect::<Vec<_>>(), ["a-row-1", "a-row-2"], "the newest that fit");
    assert!(json::stringify(&AgentChatStreamFrame::from(frame)).len() <= 2 * MIB);
    assert!(!host.frame(&ids(&["a"]), Some(8 * MIB)).truncated);
}

/// a thread the host can no longer read: the request says so and the stream closes
#[rt::test(paused)]
async fn a_thread_the_host_can_no_longer_read_the_request_says_so_and_the_stream_closes() {
    let rig = Rig::started(vec![snapshot_frame(snapshot(1))], on_demand(|_| None)).await;
    assert_eq!(rig.stream.request_agent_rows(&ids(&["a"])), AgentRowsOutcome::Gone);
    assert!(rig.stream.closed());
}
