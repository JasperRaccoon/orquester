//! Port of apps/daemon/src/boxes/client/connection.test.ts
use super::*;
use crate::boxes::client::mux::{MuxHandlers, MuxTransport, RawChannelSink};
use crate::boxes::testing::{BoxSysInfoOverrides, local_sys_info};
use orq_api_5::api_pkg::{
    BOX_CHANNEL_WINDOW_BYTES, BOX_MAX_FRAME_PAYLOAD, BoxChannelOpenedInfo, BoxControlMessage, BoxFsUnwatchParams, BoxFsWatchParams, BoxResponseMessage, BoxStream,
    box_methods, decode_data_frame, encode_data_frame, parse_control_message,
};
use orq_boxes_1::boxes::contracts::{BoxConnectionExt, BoxProcessExt};
use rt::stream::{finished, text};

const WINDOW: usize = BOX_CHANNEL_WINDOW_BYTES as usize;

type Sent = Rc<RefCell<Vec<BoxControlMessage>>>;

/// Each text frame goes to `on_text`, once parsed.
struct Transport(Box<dyn Fn(BoxControlMessage)>);
impl MuxTransport for Transport {
    fn send_text(&self, text: String) {
        (self.0)(parse_control_message(&text).unwrap());
    }
    fn send_binary(&self, frame: Vec<u8>) {
        decode_data_frame(&frame).unwrap();
    }
}

/// `setImmediate`.
async fn immediate() {
    rt::promise::after_microtasks(4).await;
}

fn data(ch: i64, payload: &[u8]) -> Bytes {
    encode_data_frame(ch, BoxStream::FromBox, payload).unwrap().into()
}
/// `bytes` zero bytes on stream 1 of channel `ch`, in frames of the largest allowed size.
fn feed(mux: &Rc<BoxMux>, ch: i64, bytes: usize) {
    for chunk in vec![0; bytes].chunks(BOX_MAX_FRAME_PAYLOAD) {
        mux.receive_binary(data(ch, chunk));
    }
}
fn opened(ch: i64) -> BoxControlMessage {
    BoxControlMessage::Opened { ch, info: None }
}
fn eof(ch: i64) -> BoxControlMessage {
    BoxControlMessage::Eof { ch, stream: BoxStream::FromBox }
}
fn close(ch: i64) -> BoxControlMessage {
    BoxControlMessage::Close { ch, error: None }
}
fn close_with(ch: i64, code: &str, message: &str) -> BoxControlMessage {
    BoxControlMessage::Close { ch, error: Some(BoxRpcError { code: code.into(), message: message.into() }) }
}
/// The code a `close` frame carries.
fn code_of(message: Option<&BoxControlMessage>) -> Option<String> {
    match message {
        Some(BoxControlMessage::Close { error: Some(error), .. }) => Some(error.code.clone()),
        _ => None,
    }
}
fn info() -> LinkInfo {
    LinkInfo {
        sys: Rc::new(local_sys_info(BoxSysInfoOverrides::default())),
        paths: BoxPathMap::Identity,
        agent_version: "v".into(),
        procs: Vec::new(),
        capabilities: None,
        ssh_host_key: None,
        nics: None,
    }
}

/// A connection on a mux whose outgoing frames are captured.
struct Linked {
    connection: Rc<LinkedBoxConnection>,
    mux: Rc<BoxMux>,
    sent: Sent,
    waiters: Rc<RefCell<Vec<Deferred<i64>>>>,
    seen: RefCell<Vec<i64>>,
}
impl Linked {
    /// The channel of each `open` the host sends. Answered after the current turn: the opener installs its handlers right
    /// after sending `open`, and box frames arrive in later turns, as from a socket.
    async fn next_open(&self) -> i64 {
        let already = self.sent.borrow().iter().find_map(|m| match m {
            BoxControlMessage::Open { ch, .. } if !self.seen.borrow().contains(ch) => Some(*ch),
            _ => None,
        });
        let ch = match already {
            Some(ch) => ch,
            None => {
                let next = Deferred::new();
                self.waiters.borrow_mut().push(next.clone());
                next.promise().await
            }
        };
        self.seen.borrow_mut().push(ch);
        immediate().await;
        ch
    }
    /// Whether a `close` was sent on `ch`, and what it carried.
    fn sent_close(&self, ch: i64) -> Option<BoxControlMessage> {
        self.sent.borrow().iter().find(|m| matches!(m, BoxControlMessage::Close { ch: id, .. } if *id == ch)).cloned()
    }
}
fn linked(on_control: impl Fn(&BoxControlMessage) + 'static) -> Linked {
    let sent: Sent = Rc::default();
    let waiters: Rc<RefCell<Vec<Deferred<i64>>>> = Rc::default();
    let (out, waiting) = (sent.clone(), waiters.clone());
    let transport = Transport(Box::new(move |message| {
        out.borrow_mut().push(message.clone());
        on_control(&message);
        if let BoxControlMessage::Open { ch, .. } = message
            && !waiting.borrow().is_empty()
        {
            waiting.borrow_mut().remove(0).resolve(ch);
        }
    }));
    let mux = BoxMux::new(Rc::new(transport), MuxHandlers::default());
    let connection = LinkedBoxConnection::new("b1", info(), LinkedBoxConnectionOptions::default());
    connection.attach_link(&mux, info(), None);
    Linked { connection, mux, sent, waiters, seen: RefCell::default() }
}
fn start_read(connection: &Rc<LinkedBoxConnection>, path: &'static str, options: BoxReadFileOptions) -> Promise<Result<Readable>> {
    let connection = connection.clone();
    rt::spawn(async move { connection.read_file(path, options).await })
}

/// "a box that sends past its credit window gets the channel closed, not buffered"
#[rt::test]
async fn a_box_that_sends_past_its_credit_window_gets_the_channel_closed() {
    let l = linked(|_| {});
    let download = start_read(&l.connection, "/big", BoxReadFileOptions::default());
    let ch = l.next_open().await;
    l.mux.receive_control(opened(ch));
    let readable = download.await.unwrap();
    readable.pause();
    let completion = finished(&readable);
    // A whole window is fine even unread; one byte more is not.
    feed(&l.mux, ch, WINDOW);
    assert!(!l.sent.borrow().iter().any(|m| matches!(m, BoxControlMessage::Close { .. })));
    l.mux.receive_binary(data(ch, &[0]));
    l.mux.receive_control(eof(ch));
    l.mux.receive_control(close(ch));
    readable.resume();
    assert_eq!(completion.await.unwrap_err().code(), Some("WINDOW_EXCEEDED"));
    assert_eq!(code_of(l.sent_close(ch).as_ref()).as_deref(), Some("WINDOW_EXCEEDED"));
}

/// "credit returned to the box reopens the window"
#[rt::test]
async fn credit_returned_to_the_box_reopens_the_window() {
    let credited = Cell::new(0);
    let consumed_window: Deferred<()> = Deferred::new();
    let credit_returned = consumed_window.clone();
    let l = linked(move |message| {
        if let BoxControlMessage::Credit { bytes, .. } = message {
            credited.set(credited.get() + bytes);
            if credited.get() >= BOX_CHANNEL_WINDOW_BYTES {
                credit_returned.resolve(());
            }
        }
    });
    let download = start_read(&l.connection, "/big", BoxReadFileOptions::default());
    let ch = l.next_open().await;
    l.mux.receive_control(opened(ch));
    let readable = download.await.unwrap();
    let got: Rc<Cell<usize>> = Rc::default();
    let total = got.clone();
    readable.on_data(move |chunk| total.set(total.get() + chunk.len()));
    feed(&l.mux, ch, WINDOW);
    consumed_window.promise().await;
    feed(&l.mux, ch, WINDOW / 2);
    l.mux.receive_control(eof(ch));
    l.mux.receive_control(close(ch));
    let ended: Deferred<()> = Deferred::new();
    let end = ended.clone();
    readable.once_end(move || {
        end.resolve(());
    });
    ended.promise().await;
    assert_eq!(got.get(), WINDOW * 3 / 2);
    assert!(l.sent_close(ch).is_none());
}

#[derive(Default)]
struct Sink {
    frames: RefCell<Vec<BoxControlMessage>>,
    bytes: Cell<usize>,
}
impl RawChannelSink for Sink {
    fn control(&self, message: BoxControlMessage) {
        self.frames.borrow_mut().push(message);
    }
    fn data(&self, _: BoxStream, payload: Bytes) {
        self.bytes.set(self.bytes.get() + payload.len());
    }
    fn lost(&self) {}
}

/// "raw (relayed) channels are held to the window too, and both ends learn of the close"
#[rt::test]
async fn raw_channels_are_held_to_the_window_too() {
    let l = linked(|_| {});
    let sink = Rc::new(Sink::default());
    let id = l.mux.open_raw(BoxChannelSpec::Tcp { host: None, port: 1 }, sink.clone());
    l.mux.receive_control(opened(id));
    feed(&l.mux, id, WINDOW);
    // The relay's client acknowledged half of it.
    l.mux.send_raw(id, BoxControlMessage::Credit { ch: id, bytes: BOX_CHANNEL_WINDOW_BYTES / 2 });
    feed(&l.mux, id, WINDOW / 2);
    assert_eq!(sink.bytes.get(), WINDOW * 3 / 2);
    l.mux.receive_binary(data(id, &[0]));
    assert_eq!(sink.bytes.get(), WINDOW * 3 / 2);
    assert_eq!(code_of(sink.frames.borrow().last()).as_deref(), Some("WINDOW_EXCEEDED"));
    assert_eq!(code_of(l.sent.borrow().last()).as_deref(), Some("WINDOW_EXCEEDED"));
    // Nothing more reaches the sink.
    l.mux.receive_binary(data(id, &[0]));
    assert_eq!(sink.bytes.get(), WINDOW * 3 / 2);
}

/// "output a box sends after its eof is dropped, never pushed after the end"
#[rt::test]
async fn output_a_box_sends_after_its_eof_is_dropped() {
    let l = linked(|_| {});
    let process = l.connection.exec(BoxExecOptions { command: "x".into(), ..Default::default() }).unwrap();
    let errors: Rc<RefCell<Vec<String>>> = Rc::default();
    let failed = errors.clone();
    process.stdout().on_error(move |error| failed.borrow_mut().push(error.to_string()));
    let failed = errors.clone();
    process.on_error(move |error| failed.borrow_mut().push(error.to_string()));
    let out: Rc<RefCell<String>> = Rc::default();
    let read = out.clone();
    process.stdout().on_data(move |chunk| read.borrow_mut().push_str(&text(chunk)));
    let ch = l.next_open().await;
    l.mux.receive_control(BoxControlMessage::Opened { ch, info: Some(BoxChannelOpenedInfo { pid: Some(1), ..Default::default() }) });
    l.mux.receive_binary(data(ch, b"tail"));
    l.mux.receive_control(eof(ch));
    // A late frame on the finished stream, in the same turn (before `end` was read).
    l.mux.receive_binary(data(ch, b"late"));
    l.mux.receive_control(BoxControlMessage::Exit { ch, code: Some(0), signal: None });
    finished(&process.stdout()).await.unwrap();
    assert_eq!(*out.borrow(), "tail");
    assert!(errors.borrow().is_empty(), "{:?}", errors.borrow());
}

/// "an `opened` and a failing `close` that arrive together reject with the box's error"
#[rt::test]
async fn an_opened_and_a_failing_close_that_arrive_together_reject() {
    let l = linked(|_| {});
    let download = start_read(&l.connection, "/denied", BoxReadFileOptions::default());
    let ch = l.next_open().await;
    l.mux.receive_control(BoxControlMessage::Opened { ch, info: Some(BoxChannelOpenedInfo { size: Some(10), ..Default::default() }) });
    l.mux.receive_control(close_with(ch, "EIO", "read failed"));
    let error = download.await.unwrap_err();
    assert_eq!((error.code(), error.message()), (Some("EIO"), "read failed"));

    let connection = l.connection.clone();
    let tcp = rt::spawn(async move { connection.open_tcp(5432, None).await });
    let ch = l.next_open().await;
    l.mux.receive_control(opened(ch));
    l.mux.receive_control(close_with(ch, "ECONNRESET", "reset"));
    assert_eq!(tcp.await.unwrap_err().code(), Some("ECONNRESET"));
}

/// "a file read never yields more than the length asked for"
#[rt::test]
async fn a_file_read_never_yields_more_than_the_length_asked_for() {
    let l = linked(|_| {});
    let download = start_read(&l.connection, "/f", BoxReadFileOptions { offset: Some(0), length: Some(4), signal: None });
    let ch = l.next_open().await;
    l.mux.receive_control(opened(ch));
    let readable = download.await.unwrap();
    let got: Rc<RefCell<String>> = Rc::default();
    let read = got.clone();
    readable.on_data(move |chunk| read.borrow_mut().push_str(&text(chunk)));
    let completion = finished(&readable);
    l.mux.receive_binary(data(ch, b"abcd"));
    l.mux.receive_binary(data(ch, b"efgh"));
    l.mux.receive_control(eof(ch));
    l.mux.receive_control(close(ch));
    readable.resume();
    assert_eq!(completion.await.unwrap_err().code(), Some("TOO_LONG"));
    assert!(!got.borrow().contains('e'));
    assert_eq!(code_of(l.sent_close(ch).as_ref()).as_deref(), Some("TOO_LONG"));
}

/// `detached`, or `error <code>`: whichever comes first.
fn outcome(process: &Rc<dyn BoxProcess>) -> Promise<String> {
    let first: Deferred<String> = Deferred::new();
    let promise = first.promise();
    let detached = first.clone();
    process.once_detached(move || {
        detached.resolve("detached".into());
    });
    process.once_error(move |error| {
        first.resolve(format!("error {}", error.code().unwrap_or("undefined")));
    });
    promise
}

/// "a detached process's channel lost before it opened is a detach, not an error"
#[rt::test]
async fn a_detached_process_channel_lost_before_it_opened_is_a_detach() {
    let l = linked(|_| {});
    let process = l.connection.attach("p1", 10).unwrap();
    let ended = outcome(&process);
    l.next_open().await;
    // The link drops before `opened`.
    l.connection.detach_link(Some(&l.mux));
    l.mux.shutdown();
    assert_eq!(ended.await, "detached");

    // Same for a box that is still away when the open would have to go out.
    let away = LinkedBoxConnection::new("b2", info(), LinkedBoxConnectionOptions::default());
    let viewer = away.attach("p2", 0).unwrap();
    let later = outcome(&viewer);
    away.reject_waiters(Error::new("gone").with_code("BOX_DISCONNECTED"));
    assert_eq!(later.await, "detached");
}

/// A mux that answers every request at once, recording what was sent on it.
fn answering() -> (Rc<BoxMux>, Sent) {
    let sent: Sent = Rc::default();
    let slot: Rc<RefCell<Weak<BoxMux>>> = Rc::default();
    let (out, this) = (sent.clone(), slot.clone());
    let transport = Transport(Box::new(move |message| {
        out.borrow_mut().push(message.clone());
        if let BoxControlMessage::Req(request) = message {
            let mux = this.borrow().clone();
            rt::spawn(async move {
                immediate().await;
                if let Some(mux) = mux.upgrade() {
                    mux.receive_control(BoxControlMessage::Res(BoxResponseMessage::Ok { id: request.id, result: Value::Null }));
                }
            })
            .detach();
        }
    }));
    let mux = BoxMux::new(Rc::new(transport), MuxHandlers::default());
    slot.replace(Rc::downgrade(&mux));
    (mux, sent)
}

/// "an unwatch asked while the link is down is not undone by the next link's replay"
#[rt::test]
async fn an_unwatch_asked_while_the_link_is_down_is_not_undone_by_the_replay() {
    let connection = LinkedBoxConnection::new("b1", info(), LinkedBoxConnectionOptions { replay: Some(true), ..Default::default() });
    let (first, _) = answering();
    connection.attach_link(&first, info(), None);
    let watch = |watch_id: &str, path: &str| BoxFsWatchParams { watch_id: watch_id.into(), path: path.into(), recursive: false, ignore: None };
    connection.request(box_methods::FsWatch, watch("w1", "/d"), BoxRequestOptions::default()).await.unwrap();
    connection.request(box_methods::FsWatch, watch("w2", "/e"), BoxRequestOptions::default()).await.unwrap();
    connection.detach_link(Some(&first));

    let asking = connection.clone();
    let unwatched =
        rt::spawn(async move { asking.request(box_methods::FsUnwatch, BoxFsUnwatchParams { watch_id: "w1".into() }, BoxRequestOptions::default()).await });
    let (second, sent) = answering();
    connection.attach_link(&second, info(), None);
    unwatched.await.unwrap();
    let mut requests: Vec<(String, String)> = sent
        .borrow()
        .iter()
        .filter_map(|m| match m {
            BoxControlMessage::Req(request) => Some((request.method.clone(), request.params["watchId"].as_str().unwrap_or_default().to_owned())),
            _ => None,
        })
        .collect();
    requests.sort();
    assert_eq!(requests, [("fs.unwatch".to_owned(), "w1".to_owned()), ("fs.watch".to_owned(), "w2".to_owned())]);
}

/// A mux that answers a request by failing it while `failures` last, and the watches asked for on it.
fn failing(failures: usize) -> (Rc<BoxMux>, Rc<RefCell<Vec<String>>>) {
    let asked: Rc<RefCell<Vec<String>>> = Rc::default();
    let slot: Rc<RefCell<Weak<BoxMux>>> = Rc::default();
    let (out, this, left) = (asked.clone(), slot.clone(), Cell::new(failures));
    let transport = Transport(Box::new(move |message| {
        let BoxControlMessage::Req(request) = message else { return };
        if request.method == "fs.watch" {
            out.borrow_mut().push(request.params["watchId"].as_str().unwrap().to_owned());
        }
        let answer = if left.get() > 0 {
            left.set(left.get() - 1);
            BoxResponseMessage::Err { id: request.id, error: Some(BoxRpcError { code: "ENOENT".into(), message: "no such directory".into() }) }
        } else {
            BoxResponseMessage::Ok { id: request.id, result: Value::Null }
        };
        let mux = this.borrow().clone();
        rt::spawn(async move {
            immediate().await;
            if let Some(mux) = mux.upgrade() {
                mux.receive_control(BoxControlMessage::Res(answer));
            }
        })
        .detach();
    }));
    let mux = BoxMux::new(Rc::new(transport), MuxHandlers::default());
    slot.replace(Rc::downgrade(&mux));
    (mux, asked)
}

/// "a watch the box fails to restore on a new link is told once and asked for again until the box has it"
#[rt::test(paused)]
async fn a_watch_the_box_fails_to_restore_is_asked_for_again() {
    let lost: Rc<RefCell<Vec<String>>> = Rc::default();
    let told = lost.clone();
    let on_watch_lost: OnWatchLost = Rc::new(move |watch_id, error| told.borrow_mut().push(format!("{watch_id} {}", error.code().unwrap())));
    let connection = LinkedBoxConnection::new("b1", info(), LinkedBoxConnectionOptions { replay: Some(true), on_watch_lost: Some(on_watch_lost) });
    let (first, _) = failing(0);
    connection.attach_link(&first, info(), None);
    let watch = |watch_id: &str, path: &str| BoxFsWatchParams { watch_id: watch_id.into(), path: path.into(), recursive: false, ignore: None };
    connection.request(box_methods::FsWatch, watch("w1", "/d"), BoxRequestOptions::default()).await.unwrap();
    connection.request(box_methods::FsWatch, watch("w2", "/e"), BoxRequestOptions::default()).await.unwrap();
    connection.detach_link(Some(&first));

    // Both fail twice; w2 is given up between its second and third time.
    let (second, asked) = failing(4);
    connection.attach_link(&second, info(), None);
    rt::time::sleep(1_500).await;
    assert_eq!(*asked.borrow(), ["w1", "w2", "w1", "w2"]);
    assert_eq!(*lost.borrow(), ["w1 ENOENT", "w2 ENOENT"]);
    connection.request(box_methods::FsUnwatch, BoxFsUnwatchParams { watch_id: "w2".into() }, BoxRequestOptions::default()).await.unwrap();
    rt::time::sleep(120_000).await;
    assert_eq!(*asked.borrow(), ["w1", "w2", "w1", "w2", "w1"]);
}

/// "a watch waiting to be asked for again is asked for once when the same mux is attached again"
#[rt::test(paused)]
async fn a_watch_waiting_to_be_asked_for_again_is_asked_for_once_when_the_same_mux_is_attached_again() {
    let connection = LinkedBoxConnection::new("b1", info(), LinkedBoxConnectionOptions { replay: Some(true), ..Default::default() });
    let (first, _) = failing(0);
    connection.attach_link(&first, info(), None);
    let watch = BoxFsWatchParams { watch_id: "w1".into(), path: "/d".into(), recursive: false, ignore: None };
    connection.request(box_methods::FsWatch, watch, BoxRequestOptions::default()).await.unwrap();
    connection.detach_link(Some(&first));

    // A relay socket outlives the box's links: its mux is detached and attached again.
    let (relay, asked) = failing(2);
    connection.attach_link(&relay, info(), None);
    rt::time::sleep(500).await;
    connection.detach_link(Some(&relay));
    connection.attach_link(&relay, info(), None);
    rt::time::sleep(120_000).await;
    assert_eq!(*asked.borrow(), ["w1", "w1", "w1"]);
}

/// "an `exit` that arrives together with `opened` still comes after spawn"
#[rt::test]
async fn an_exit_that_arrives_together_with_opened_still_comes_after_spawn() {
    let l = linked(|_| {});
    let process = l.connection.exec(BoxExecOptions { command: "x".into(), ..Default::default() }).unwrap();
    let events: Rc<RefCell<Vec<String>>> = Rc::default();
    let (spawned, exited, process_of) = (events.clone(), events.clone(), Rc::downgrade(&process));
    process.on_spawn(move || spawned.borrow_mut().push(format!("spawn {:?}", process_of.upgrade().and_then(|process| process.pid()))));
    process.on_exit(move |code, signal| exited.borrow_mut().push(format!("exit {code:?} {signal:?}")));
    process.kill(None);
    let ch = l.next_open().await;
    l.mux.receive_control(BoxControlMessage::Opened { ch, info: Some(BoxChannelOpenedInfo { pid: Some(5), ..Default::default() }) });
    l.mux.receive_control(BoxControlMessage::Exit { ch, code: None, signal: Some("SIGTERM".into()) });
    l.mux.receive_control(close(ch));
    immediate().await;
    assert_eq!(*events.borrow(), ["spawn Some(5)", r#"exit None Some("SIGTERM")"#]);
    assert_eq!((process.killed(), process.signal_code()), (true, Some("SIGTERM".to_owned())));
    assert!(l.sent.borrow().contains(&BoxControlMessage::Signal { ch, signal: "SIGTERM".into() }));
}

/// "an aborted process whose open fails reports one error"
#[rt::test]
async fn an_aborted_process_whose_open_fails_reports_one_error() {
    for abort_first in [true, false] {
        let away = LinkedBoxConnection::new("b1", info(), LinkedBoxConnectionOptions::default());
        let abort = rt::abort::AbortController::new();
        let process = away.exec(BoxExecOptions { command: "x".into(), signal: Some(abort.signal()), ..Default::default() }).unwrap();
        let errors: Rc<RefCell<Vec<String>>> = Rc::default();
        let failed = errors.clone();
        process.on_error(move |error| failed.borrow_mut().push(error.code().unwrap_or_default().to_owned()));
        if abort_first {
            abort.abort();
        }
        away.reject_waiters(Error::new("gone").with_code("BOX_REVOKED"));
        immediate().await;
        abort.abort();
        assert_eq!(*errors.borrow(), [if abort_first { "ABORT_ERR" } else { "BOX_REVOKED" }]);
    }
}

/// "an upload whose source fails is given up, also before the channel opened"
#[rt::test]
async fn an_upload_whose_source_fails_is_given_up() {
    for early in [true, false] {
        let l = linked(|_| {});
        let source = PassThrough::new();
        let (connection, data) = (l.connection.clone(), source.clone().into());
        let upload = rt::spawn(async move { connection.write_file("/f", BoxFileData::Stream(data), BoxWriteFileOptions::default()).await });
        let ch = l.next_open().await;
        if early {
            source.destroy_with(Error::new("broken"));
            immediate().await;
        }
        l.mux.receive_control(opened(ch));
        immediate().await;
        source.destroy_with(Error::new("broken"));
        assert_eq!(upload.await.unwrap_err().message(), "broken");
        assert_eq!(l.sent_close(ch), Some(close_with(ch, "SOURCE_FAILED", "broken")));
    }
}

/// "a forward refuses the host port a service on [::1] has"
#[rt::test]
async fn a_forward_refuses_the_host_port_a_service_on_v6_loopback_has() {
    let l = linked(|_| {});
    let service = create_server(ServerOptions::default(), |_| {});
    if service.listen((0, "::1")).await.is_err() {
        return; // no IPv6 loopback here
    }
    let host_port = service.port();
    let ask = || l.connection.forward_to_host(3000, BoxForwardToHostOptions { host_port: Some(host_port) });
    assert_eq!(ask().await.err().unwrap().code(), Some("EADDRINUSE"));
    service.close().await.unwrap();
    let forward = ask().await.unwrap();
    assert_eq!(forward.host_port(), host_port);
    // Nor can a service take it there while the forward is up.
    let late = create_server(ServerOptions::default(), |_| {});
    assert_eq!(late.listen((host_port, "::1")).await.unwrap_err().code(), Some("EADDRINUSE"));
    forward.close().await.unwrap();
}

/// "a forwarded client that is gone before the channel opens closes the channel"
#[rt::test]
async fn a_forwarded_client_that_is_gone_before_the_channel_opens_closes_the_channel() {
    for reset in [true, false] {
        let closed: Deferred<()> = Deferred::new();
        let on_close = closed.clone();
        let l = linked(move |message| {
            if matches!(message, BoxControlMessage::Close { .. }) {
                on_close.resolve(());
            }
        });
        let forward = l.connection.forward_to_host(3000, BoxForwardToHostOptions::default()).await.unwrap();
        let client = rt::net::create_connection((forward.host_port(), "127.0.0.1"));
        client.on_error(|_| {});
        client.resume();
        let gone: Deferred<()> = Deferred::new();
        let went = gone.clone();
        client.once_close(move || {
            went.resolve(());
        });
        let ch = l.next_open().await;
        if reset {
            client.reset_and_destroy();
        } else {
            forward.close().await.unwrap();
        }
        gone.promise().await;
        l.mux.receive_control(opened(ch));
        closed.promise().await;
        assert!(l.sent_close(ch).is_some());
        forward.close().await.unwrap();
    }
}

// Not in the TS suite.

/// The caller's order on the wire: an `open` goes out before a request made after it.
#[rt::test]
async fn an_exec_goes_out_before_what_is_asked_after_it() {
    let l = linked(|_| {});
    let _process = l.connection.exec(BoxExecOptions { command: "x".into(), ..Default::default() }).unwrap();
    let connection = l.connection.clone();
    rt::spawn(async move { connection.request_raw("proc.list", Value::Null, BoxRequestOptions::default()).await }).detach();
    immediate().await;
    let kinds: Vec<_> = l.sent.borrow().iter().map(|m| matches!(m, BoxControlMessage::Open { .. })).collect();
    assert_eq!(kinds, [true, false]);
}

/// An abort kills the process in the box and reports it as Node does.
#[rt::test]
async fn an_abort_kills_the_process_and_errors() {
    let l = linked(|_| {});
    let abort = rt::abort::AbortController::new();
    let process = l.connection.exec(BoxExecOptions { command: "x".into(), signal: Some(abort.signal()), ..Default::default() }).unwrap();
    let errors: Rc<RefCell<Vec<String>>> = Rc::default();
    let failed = errors.clone();
    process.on_error(move |error| failed.borrow_mut().push(format!("{} {:?} {}", error.name(), error.code(), error.message())));
    let ch = l.next_open().await;
    l.mux.receive_control(BoxControlMessage::Opened { ch, info: Some(BoxChannelOpenedInfo { pid: Some(5), ..Default::default() }) });
    immediate().await;
    abort.abort();
    assert_eq!(*errors.borrow(), [r#"AbortError Some("ABORT_ERR") The operation was aborted"#]);
    assert_eq!(l.sent.borrow().last(), Some(&BoxControlMessage::Signal { ch, signal: "SIGTERM".into() }));
}

/// TS only casts a frame: one with an odd detail still ends its channel, and an odd error is still an error.
#[rt::test]
async fn a_frame_with_odd_details_still_counts() {
    let receive = |l: &Linked, text: String| l.mux.receive_control(parse_control_message(&text).unwrap());
    let l = linked(|_| {});
    let connection = l.connection.clone();
    let upload = rt::spawn(async move { connection.write_file("/f", "x".into(), BoxWriteFileOptions::default()).await });
    let ch = l.next_open().await;
    receive(&l, format!(r#"{{"t":"opened","ch":{ch},"info":"none"}}"#));
    l.mux.receive_control(eof(ch));
    receive(&l, format!(r#"{{"t":"close","ch":{ch},"error":"disk full"}}"#));
    assert!(upload.await.is_err());

    let process = l.connection.exec(BoxExecOptions { command: "x".into(), ..Default::default() }).unwrap();
    let exited: Deferred<Option<i64>> = Deferred::new();
    let exit = exited.clone();
    process.once_exit(move |code, _| {
        exit.resolve(code);
    });
    let ch = l.next_open().await;
    l.mux.receive_control(opened(ch));
    receive(&l, format!(r#"{{"t":"exit","ch":{ch},"code":3,"signal":15}}"#));
    assert_eq!(exited.promise().await, Some(3));
}
