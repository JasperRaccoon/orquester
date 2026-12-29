//! Port of apps/daemon/src/session-stream.test.ts
use super::*;
use rt::events::Emitter;
use rt::promise::{Deferred, Promise, tick};
use serde_json::json;

/// A socket whose send buffer only drains when the test flushes it.
#[derive(Default)]
struct FakeSocket {
    frames: RefCell<Vec<Value>>,
    pending: RefCell<Vec<(usize, Option<SocketSent>)>>,
    buffered: Cell<usize>,
}
impl SessionStreamSocket for FakeSocket {
    fn buffered_amount(&self) -> usize {
        self.buffered.get()
    }
    fn send(&self, data: &str, cb: Option<SocketSent>) -> Result<()> {
        let size = str16::len(data);
        self.frames.borrow_mut().push(json::parse(data)?);
        self.pending.borrow_mut().push((size, cb));
        self.buffered.set(self.buffered.get() + size);
        Ok(())
    }
}
impl FakeSocket {
    fn written(&self, (size, cb): (usize, Option<SocketSent>)) {
        self.buffered.set(self.buffered.get() - size);
        if let Some(cb) = cb {
            cb(Ok(()));
        }
    }
    /// A slow link: write out `bytes` of what is queued, oldest first, firing callbacks of whole frames.
    fn drain(&self, mut bytes: usize) {
        loop {
            let write = {
                let mut pending = self.pending.borrow_mut();
                match pending.first_mut() {
                    None => return,
                    Some((size, _)) if bytes < *size => {
                        *size -= bytes;
                        self.buffered.set(self.buffered.get() - bytes);
                        return;
                    }
                    Some(_) => pending.remove(0),
                }
            };
            bytes -= write.0;
            self.written(write);
        }
    }
    /// Write out every queued frame, firing their callbacks in order.
    fn flush(&self) {
        for write in self.pending.take() {
            self.written(write);
        }
    }
    fn take(&self) -> Vec<Value> {
        self.frames.take()
    }
    /// The `t` of each frame taken.
    fn take_kinds(&self) -> Vec<String> {
        self.take().iter().map(|frame| kind(frame).to_owned()).collect()
    }
}

struct FakeSessions {
    output: Emitter<String>,
    exit: Emitter<i64>,
    status: Cell<SessionStatus>,
    exists: Cell<bool>,
    snapshot: RefCell<String>,
    /// When set, `scrollback` waits on it (a capture in flight).
    capture: RefCell<Option<Deferred<()>>>,
    scrollbacks: Cell<usize>,
    resizes: RefCell<Vec<(i64, i64)>>,
    inputs: RefCell<Vec<String>>,
    settle: RefCell<Option<Deferred<()>>>,
    settle_signal: RefCell<Option<AbortSignal>>,
}
#[async_trait(?Send)]
impl SessionStreamSessions for FakeSessions {
    fn get(&self, id: &str) -> Option<SessionSummary> {
        self.exists.get().then(|| SessionSummary { id: id.to_owned(), status: self.status.get(), ..Default::default() })
    }
    async fn scrollback(&self, _id: &str) -> String {
        self.scrollbacks.set(self.scrollbacks.get() + 1);
        let capture = self.capture.borrow().as_ref().map(Deferred::promise);
        if let Some(capture) = capture {
            capture.await;
        }
        self.snapshot.borrow().clone()
    }
    fn subscribe(&self, _id: &str, on_output: Rc<dyn Fn(&str)>, on_exit: Rc<dyn Fn(i64)>) -> rt::events::Subscription {
        let (output, exit) = (self.output.on(move |data| on_output(data)), self.exit.on(move |code| on_exit(*code)));
        rt::events::Subscription::new(move || {
            output.off();
            exit.off();
        })
    }
    fn input(&self, _id: &str, data: &str) {
        self.inputs.borrow_mut().push(data.to_owned());
    }
    fn resize(&self, _id: &str, cols: i64, rows: i64) {
        self.resizes.borrow_mut().push((cols, rows));
    }
    async fn settle_resize(&self, _id: &str, signal: Option<AbortSignal>) {
        *self.settle_signal.borrow_mut() = signal;
        let settle = self.settle.borrow().as_ref().map(Deferred::promise);
        if let Some(settle) = settle {
            settle.await;
        }
    }
}
impl FakeSessions {
    fn out(&self, data: &str) {
        self.output.emit(&data.to_owned());
    }
    /// Make the next captures wait.
    fn hold_capture(&self) -> Deferred<()> {
        self.capture.borrow_mut().insert(Deferred::new()).clone()
    }
    fn hold_settle(&self) -> Deferred<()> {
        self.settle.borrow_mut().insert(Deferred::new()).clone()
    }
}

struct Rig {
    socket: Rc<FakeSocket>,
    sessions: Rc<FakeSessions>,
    stream: Rc<SessionStream>,
}
impl Rig {
    fn new() -> Self {
        Self::with_limits(100, 20)
    }
    fn with_limits(high_water: usize, low_water: usize) -> Self {
        let socket = Rc::new(FakeSocket::default());
        let sessions = Rc::new(FakeSessions {
            output: Emitter::new(),
            exit: Emitter::new(),
            status: Cell::new(SessionStatus::Running),
            exists: Cell::new(true),
            snapshot: RefCell::new("SNAP".to_owned()),
            capture: RefCell::default(),
            scrollbacks: Cell::new(0),
            resizes: RefCell::default(),
            inputs: RefCell::default(),
            settle: RefCell::default(),
            settle_signal: RefCell::default(),
        });
        let stream = create_session_stream(socket.clone(), sessions.clone(), SessionStreamLimits { high_water, low_water });
        Self { socket, sessions, stream }
    }
    /// A frame from the client, handled as far as it goes at once.
    fn message(&self, frame: Value) -> Promise<()> {
        let stream = self.stream.clone();
        rt::spawn(async move { stream.on_message(&frame.to_string()).await })
    }
    /// A rig watching "s", its snapshot frame taken.
    async fn watching() -> Self {
        let rig = Self::new();
        rig.message(json!({ "t": "sub", "id": "s" })).await;
        rig.socket.take();
        rig
    }
}

fn kind(frame: &Value) -> &str {
    frame["t"].as_str().unwrap()
}
fn is_replay(frame: &Value) -> bool {
    kind(frame) == "out" && frame["replay"] == json!(true)
}
fn out(data: &str) -> Value {
    json!({ "t": "out", "id": "s", "data": data })
}
fn replay(data: &str) -> Value {
    json!({ "t": "out", "id": "s", "data": data, "replay": true })
}
fn reset() -> Value {
    json!({ "t": "reset", "id": "s" })
}
fn end() -> Value {
    json!({ "t": "end", "id": "s" })
}
/// The live output among the frames.
fn live(frames: &[Value]) -> String {
    frames.iter().filter(|frame| kind(frame) == "out" && !is_replay(frame)).map(|frame| frame["data"].as_str().unwrap()).collect()
}

// subscribe.

/// "sends the snapshot as a replay, then live output"
#[rt::test]
async fn sends_the_snapshot_then_live_output() {
    let rig = Rig::new();
    rig.message(json!({ "t": "sub", "id": "s" })).await;
    rig.sessions.out("live");
    assert_eq!(rig.socket.take(), [replay("SNAP"), out("live")]);
}

/// "output produced during the capture follows the snapshot instead of being lost"
#[rt::test]
async fn output_during_the_capture_follows_the_snapshot() {
    let rig = Rig::new();
    let capture = rig.sessions.hold_capture();
    let done = rig.message(json!({ "t": "sub", "id": "s" }));
    rig.sessions.out("during");
    capture.resolve(());
    done.await;
    assert_eq!(rig.socket.take(), [replay("SNAP"), out("during")]);
}

/// "an unsub during the capture wins and nothing streams"
#[rt::test]
async fn an_unsub_during_the_capture_wins() {
    let rig = Rig::new();
    let capture = rig.sessions.hold_capture();
    let done = rig.message(json!({ "t": "sub", "id": "s" }));
    rig.message(json!({ "t": "unsub", "id": "s" })).await;
    capture.resolve(());
    done.await;
    rig.sessions.out("late");
    assert!(rig.socket.take().is_empty());
    assert_eq!(rig.sessions.output.listener_count(), 0);
}

/// "an unknown session ends at once"
#[rt::test]
async fn an_unknown_session_ends_at_once() {
    let rig = Rig::new();
    rig.sessions.exists.set(false);
    rig.message(json!({ "t": "sub", "id": "s" })).await;
    assert_eq!(rig.socket.take(), [end()]);
}

/// "a session that exited before the sub gets its snapshot then end"
#[rt::test]
async fn an_exited_session_gets_its_snapshot_then_end() {
    let rig = Rig::new();
    rig.sessions.status.set(SessionStatus::Exited);
    rig.message(json!({ "t": "sub", "id": "s" })).await;
    assert_eq!(rig.socket.take(), [replay("SNAP"), end()]);
    assert_eq!(rig.sessions.output.listener_count(), 0);
}

/// "an exit during the capture ends after the snapshot, once"
#[rt::test]
async fn an_exit_during_the_capture_ends_after_the_snapshot_once() {
    let rig = Rig::new();
    let capture = rig.sessions.hold_capture();
    let done = rig.message(json!({ "t": "sub", "id": "s" }));
    rig.sessions.exit.emit(&0);
    rig.sessions.status.set(SessionStatus::Exited);
    capture.resolve(());
    done.await;
    assert_eq!(rig.socket.take(), [replay("SNAP"), end()]);
}

// backpressure.

/// "output past the high-water mark is held, not sent, until the socket drains"
#[rt::test]
async fn output_past_the_high_water_mark_is_held_until_the_drain() {
    let Rig { socket, sessions, stream: _stream } = Rig::watching().await;
    let big = "x".repeat(150);
    sessions.out(&big); // sent: the buffer was below the mark
    sessions.out("held-1");
    sessions.out("held-2");
    assert_eq!(socket.take(), [out(&big)]);
    socket.flush(); // the write callbacks see the drain
    assert_eq!(socket.take(), [out("held-1held-2")]);
    sessions.out("live");
    assert_eq!(socket.take(), [out("live")]);
    assert_eq!(sessions.scrollbacks.get(), 1, "no resync when the held output fit its budget");
}

/// "held output past its budget is dropped; the drain brings reset, a fresh snapshot, then live output"
#[rt::test]
async fn held_output_past_its_budget_is_dropped_and_resynced() {
    let Rig { socket, sessions, stream: _stream } = Rig::watching().await;
    sessions.out(&"x".repeat(150));
    sessions.out(&"y".repeat(120)); // held, over the 100-char budget: overflowed
    sessions.out("dropped");
    assert_eq!(socket.take_kinds(), ["out"]);
    assert_eq!(sessions.scrollbacks.get(), 1, "no resync while the socket is still backed up");
    sessions.snapshot.replace("FRESH".to_owned());
    socket.flush();
    tick().await;
    sessions.out("after");
    assert_eq!(socket.take(), [reset(), replay("FRESH"), out("after")]);
}

/// "a partial drain above the low-water mark keeps holding"
#[rt::test]
async fn a_partial_drain_keeps_holding() {
    let Rig { socket, sessions, stream: _stream } = Rig::watching().await;
    socket.flush();
    let big = "x".repeat(150);
    sessions.out(&big);
    sessions.out("held");
    // Something else still sits in the buffer above the low-water mark.
    socket.buffered.set(socket.buffered.get() + 50);
    socket.flush();
    tick().await;
    assert_eq!(socket.take(), [out(&big)]);
    assert_eq!(sessions.scrollbacks.get(), 1);
}

/// "every terminal that overflowed is resynced; others are not"
#[rt::test]
async fn every_overflowed_terminal_is_resynced_others_are_not() {
    let rig = Rig::new();
    rig.message(json!({ "t": "sub", "id": "a" })).await;
    rig.message(json!({ "t": "sub", "id": "b" })).await;
    rig.socket.take();
    rig.socket.flush();
    rig.sessions.out(&"x".repeat(150)); // both subscribed to the same fake emitter
    assert_eq!(rig.socket.take().len(), 1, "only the first fits; the second overflowed its budget");
    rig.socket.flush();
    tick().await;
    assert_eq!(rig.socket.take(), [json!({ "t": "reset", "id": "b" }), json!({ "t": "out", "id": "b", "data": "SNAP", "replay": true })]);
}

/// "an exit while held follows the held output"
#[rt::test]
async fn an_exit_while_held_follows_the_held_output() {
    let Rig { socket, sessions, stream: _stream } = Rig::watching().await;
    sessions.out(&"x".repeat(150));
    sessions.out("tail");
    sessions.exit.emit(&0);
    socket.take();
    socket.flush();
    assert_eq!(socket.take(), [out("tail"), end()]);
}

/// "an exit while overflowed is delivered after the resync snapshot"
#[rt::test]
async fn an_exit_while_overflowed_follows_the_resync() {
    let Rig { socket, sessions, stream: _stream } = Rig::watching().await;
    sessions.out(&"x".repeat(150));
    sessions.out(&"y".repeat(120));
    sessions.exit.emit(&1);
    assert_eq!(socket.take_kinds(), ["out"]);
    socket.flush();
    tick().await;
    assert_eq!(socket.take(), [reset(), replay("SNAP"), end()]);
}

/// "output held during a resync that outgrows the budget triggers another resync"
#[rt::test]
async fn output_outgrowing_the_budget_during_a_resync_triggers_another() {
    let Rig { socket, sessions, stream: _stream } = Rig::watching().await;
    sessions.out(&"x".repeat(150));
    sessions.out(&"y".repeat(120));
    socket.take();
    let capture = sessions.hold_capture();
    socket.flush();
    sessions.out(&"z".repeat(150)); // held during the capture, over budget: dropped
    capture.resolve(());
    tick().await;
    assert_eq!(socket.take_kinds(), ["reset", "out"]);
    assert_eq!(sessions.scrollbacks.get(), 2);
    // The snapshot frames drain: the stale terminal is resynced again.
    sessions.capture.take();
    socket.flush();
    tick().await;
    assert_eq!(sessions.scrollbacks.get(), 3);
    assert_eq!(socket.take_kinds(), ["reset", "out"]);
}

/// "a slow link behind a snapshot near the budget does not loop on snapshots": a snapshot almost as large as the high-water mark, modest output,
/// and a link that drains a little more than it gets.
#[rt::test]
async fn a_slow_link_behind_a_large_snapshot_does_not_loop() {
    let rig = Rig::with_limits(1000, 250);
    rig.sessions.snapshot.replace("s".repeat(950));
    rig.message(json!({ "t": "sub", "id": "s" })).await;
    let mut produced = String::new();
    for i in 0..200 {
        // Two lines a tick, ~160 bytes framed; the link carries 200.
        for half in ["a", "b"] {
            let line = format!("line {i:03}{half} {}\n", "x".repeat(40));
            produced += &line;
            rig.sessions.out(&line);
        }
        rig.socket.drain(200);
        tick().await;
    }
    rig.socket.flush();
    let frames = rig.socket.take();
    assert_eq!(frames.iter().filter(|frame| is_replay(frame)).count(), 1, "only the subscribe snapshot");
    assert_eq!(rig.sessions.scrollbacks.get(), 1);
    assert_eq!(live(&frames), produced, "every line arrived, in order");
}

/// "after one real overflow a slow link recovers to live output"
#[rt::test]
async fn after_one_overflow_a_slow_link_recovers() {
    let rig = Rig::with_limits(1000, 250);
    rig.sessions.snapshot.replace("s".repeat(900));
    rig.message(json!({ "t": "sub", "id": "s" })).await;
    // A burst the link can't carry: one resync.
    for _ in 0..40 {
        rig.sessions.out(&"b".repeat(100));
    }
    let mut after = String::new();
    for i in 0..300 {
        let line = format!("line {i:03} {}\n", "x".repeat(30));
        rig.sessions.out(&line);
        if rig.sessions.scrollbacks.get() >= 2 {
            after += &line;
        }
        rig.socket.drain(120);
        tick().await;
    }
    rig.socket.flush();
    tick().await;
    let frames = rig.socket.take();
    assert_eq!(rig.sessions.scrollbacks.get(), 2, "the subscribe snapshot and one resync");
    assert_eq!(frames.iter().filter(|frame| kind(frame) == "reset").count(), 1);
    let last_replay = frames.iter().rposition(is_replay).unwrap();
    let live = live(&frames[last_replay + 1..]);
    assert!(!live.is_empty() && after.ends_with(&live), "live output resumed after the resync and kept up");
    assert!(live.ends_with(&format!("line 299 {}\n", "x".repeat(30))));
}

/// "pong and end are never dropped"
#[rt::test]
async fn pong_and_end_are_never_dropped() {
    let rig = Rig::watching().await;
    rig.socket.buffered.set(10_000);
    rig.message(json!({ "t": "ping" })).await;
    rig.sessions.exit.emit(&0);
    assert_eq!(rig.socket.take(), [json!({ "t": "pong" }), end()]);
}

/// "a closed socket stops everything"
#[rt::test]
async fn a_closed_socket_stops_everything() {
    let rig = Rig::watching().await;
    rig.stream.on_close();
    rig.sessions.out("late");
    rig.sessions.exit.emit(&0);
    rig.message(json!({ "t": "ping" })).await;
    assert!(rig.socket.take().is_empty());
}

// resize resync.

/// "the first resize after a sub re-snapshots once the backend applied it, not on a timer"
#[rt::test]
async fn the_first_resize_re_snapshots_once_applied() {
    let rig = Rig::watching().await;
    let settle = rig.sessions.hold_settle();
    let done = rig.message(json!({ "t": "resize", "id": "s", "cols": 120, "rows": 40 }));
    tick().await;
    assert_eq!(*rig.sessions.resizes.borrow(), [(120, 40)]);
    assert!(rig.socket.take().is_empty(), "no snapshot before the resize is applied");
    rig.sessions.snapshot.replace("WIDE".to_owned());
    settle.resolve(());
    done.await;
    assert_eq!(rig.socket.take(), [reset(), replay("WIDE")]);
    // Later resizes don't re-snapshot.
    rig.sessions.settle.take();
    rig.message(json!({ "t": "resize", "id": "s", "cols": 100, "rows": 30 })).await;
    assert!(rig.socket.take().is_empty());
}

/// "an unsub while waiting for the resize cancels the wait and the snapshot"
#[rt::test]
async fn an_unsub_while_waiting_for_the_resize_cancels_it() {
    let rig = Rig::watching().await;
    let settle = rig.sessions.hold_settle();
    let done = rig.message(json!({ "t": "resize", "id": "s", "cols": 120, "rows": 40 }));
    tick().await;
    rig.message(json!({ "t": "unsub", "id": "s" })).await;
    assert!(rig.sessions.settle_signal.borrow().as_ref().unwrap().aborted());
    settle.resolve(());
    done.await;
    assert!(rig.socket.take().is_empty());
}

/// "a frame that is no object is ignored"
#[rt::test]
async fn a_frame_that_is_no_object_is_ignored() {
    let rig = Rig::new();
    for raw in ["null", "1", "\"ping\"", "[]", "{"] {
        rig.stream.on_message(raw).await;
    }
    assert!(rig.socket.take().is_empty());
}

/// "input and resize reach the session"
#[rt::test]
async fn input_and_resize_reach_the_session() {
    let rig = Rig::new();
    rig.message(json!({ "t": "input", "id": "s", "data": "ls\r" })).await;
    rig.message(json!({ "t": "resize", "id": "s", "cols": 90.6, "rows": 20 })).await;
    assert_eq!(*rig.sessions.inputs.borrow(), ["ls\r"]);
    assert_eq!(*rig.sessions.resizes.borrow(), [(90, 20)]);
}
