//! Port of apps/daemon/src/boxes/client/connection.ts
//!
//! [`BoxConnection`] over a [`BoxMux`] that can be swapped as the link drops and returns (contracts.rs: "the object
//! stays valid across reconnects"). Used by the hub (mux over the box's WebSocket) and by `connect_box_relay` (mux over
//! a relay socket). Requests made while disconnected wait for the next link until their timeout.
use super::mux::{BOX_DISCONNECTED, BoxError, BoxMux, MuxChannel, MuxRequestOptions, disconnected_error};
use async_trait::async_trait;
use indexmap::{IndexMap, IndexSet};
use orq_api_5::api_pkg::{
    BOX_NICS_EVENT, BOX_STREAM_FROM_BOX, BOX_STREAM_STDERR, BOX_STREAM_TO_BOX, BoxAgentCapability, BoxChannelSpec, BoxDetachedProcInfo, BoxExecSpec, BoxNic,
    BoxPathMap, BoxRpcError, BoxSysInfo, parse_box_nics,
};
use orq_boxes_1::boxes::contracts::{
    BoxConnection, BoxExecOptions, BoxFileData, BoxForwardToHostOptions, BoxHostForward, BoxProcess, BoxProcessEvents, BoxReadFileOptions, BoxReadTarOptions,
    BoxRequestOptions, BoxWriteFileOptions, BoxWriteTarOptions,
};
use rt::abort::AbortSignal;
use rt::events::{Emitter, Subscription};
use rt::net::{Server, ServerOptions, Socket, create_server};
use rt::process::{SIGTERM, Signal};
use rt::promise::{Deferred, Promise};
use rt::stream::{Bytes, Callback, Duplex, DuplexOptions, PassThrough, Readable, ReadableOptions, Writable, WritableOptions};
use rt::time::{Timer, now_ms};
use rt::{Error, Result};
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

pub const DEFAULT_REQUEST_TIMEOUT_MS: i64 = 30_000;
/// How long exec/attach/open wait for a link before failing.
pub const CHANNEL_OPEN_TIMEOUT_MS: i64 = 30_000;
/// The pause before a watch the box did not restore is asked for again; doubles up to the maximum.
const WATCH_RETRY_MIN_MS: i64 = 1_000;
const WATCH_RETRY_MAX_MS: i64 = 60_000;

/// What the latest hello said.
#[derive(Clone, Debug)]
pub struct LinkInfo {
    pub sys: Rc<BoxSysInfo>,
    pub paths: BoxPathMap,
    pub agent_version: String,
    pub procs: Vec<BoxDetachedProcInfo>,
    /// The latest hello's `capabilities` (absent: none, or not told: the relay does not carry them).
    pub capabilities: Option<Vec<BoxAgentCapability>>,
    /// The latest hello's `sshHostKey` (with `ssh-server`).
    pub ssh_host_key: Option<String>,
    /// The latest NIC report (hello, then `sys.nics`); absent: not reported.
    pub nics: Option<Vec<BoxNic>>,
}

/// A Readable fed by one inbound stream, returning credit as it drains.
struct ChannelReadable {
    stream: Readable,
    held: Rc<Cell<i64>>,
    finished: Cell<bool>,
    credit: Rc<dyn Fn(i64)>,
}
impl ChannelReadable {
    fn new(credit: impl Fn(i64) + 'static) -> Self {
        let (held, credit): (Rc<Cell<i64>>, Rc<dyn Fn(i64)>) = (Rc::default(), Rc::new(credit));
        let (waiting, give) = (held.clone(), credit.clone());
        let stream = Readable::new(ReadableOptions::new().read(move |_, _| {
            let bytes = waiting.take();
            if bytes > 0 {
                give(bytes);
            }
        }));
        ChannelReadable { stream, held, finished: Cell::new(false), credit }
    }
    /// Bytes after [`Self::finish`] (a peer that sends past its eof) are dropped, never pushed after EOF.
    fn feed(&self, chunk: Bytes) {
        if self.finished.get() || self.stream.readable_ended() || self.stream.destroyed() {
            return;
        }
        let bytes = chunk.len() as i64;
        if self.stream.push(chunk) {
            (self.credit)(bytes);
        } else {
            self.held.set(self.held.get() + bytes);
        }
    }
    fn finish(&self) {
        if self.finished.replace(true) {
            return;
        }
        if !self.stream.readable_ended() && !self.stream.destroyed() {
            self.stream.push_eof();
        }
    }
}

/// Sends `chunk` toward the box, then calls back, in a later tick as a promise would. Writing to a process or a socket
/// that already ended is not an error the caller can act on.
fn send_then(channel: Rc<MuxChannel>, chunk: Bytes, done: Callback) {
    rt::spawn(async move {
        let _ = channel.send(BOX_STREAM_TO_BOX, chunk).await;
        rt::next_tick(move || done.ok());
    })
    .detach();
}

/// Listens on `port` of 127.0.0.1 and of [::1], which `localhost` reaches first; 0 picks a port free on both.
/// Half-open sockets: a client's FIN travels to the box as eof, and the box's answer can still come back.
async fn listen_on_loopback(port: u16, on_client: Rc<dyn Fn(&Socket)>) -> Result<Vec<Server>> {
    let create = || {
        let on_client = on_client.clone();
        create_server(ServerOptions { allow_half_open: true, ..Default::default() }, move |client| on_client(client))
    };
    loop {
        let (v4, v6) = (create(), create());
        v4.listen((port, "127.0.0.1")).await?;
        match v6.listen((v4.port(), "::1")).await {
            Ok(()) => return Ok(vec![v4, v6]),
            Err(error) if error.code() == Some("EADDRINUSE") => {
                v4.close().await?;
                if port != 0 {
                    return Err(error);
                }
            }
            // A host without IPv6.
            Err(_) => return Ok(vec![v4]),
        }
    }
}

/// A Writable that sends stream 0 of a channel (eof on end).
fn channel_writable(channel: &Rc<MuxChannel>) -> Writable {
    let (sender, ending) = (channel.clone(), channel.clone());
    Writable::new(WritableOptions::new().write(move |_, chunk, done| send_then(sender.clone(), chunk, done)).final_(move |_, done| {
        ending.send_eof(BOX_STREAM_TO_BOX);
        done.ok();
    }))
}

/// A Duplex over a channel: writes → stream 0, reads ← stream 1.
pub fn channel_duplex(channel: &Rc<MuxChannel>) -> Duplex {
    let held: Rc<Cell<i64>> = Rc::default();
    let ended: Rc<Cell<bool>> = Rc::default();
    let (reading, waiting) = (channel.clone(), held.clone());
    let (sender, ending, closing) = (channel.clone(), channel.clone(), channel.clone());
    let duplex = Duplex::new(
        DuplexOptions::new()
            .read(move |_, _| {
                let bytes = waiting.take();
                if bytes > 0 {
                    reading.consumed(bytes);
                }
            })
            .write(move |_, chunk, done| {
                if sender.closed() {
                    // Like writing to a socket the peer already closed: nothing to deliver to.
                    return done.ok();
                }
                send_then(sender.clone(), chunk, done);
            })
            .final_(move |_, done| {
                ending.send_eof(BOX_STREAM_TO_BOX);
                done.ok();
            })
            .destroy(move |duplex, error, done| {
                // After a graceful end of both directions the box sends `close`; a close from here would race its last
                // writes. Anything else aborts.
                if error.is_some() || !(duplex.readable_ended() && duplex.writable_finished()) {
                    closing.close(error.as_ref().map(|error| BoxRpcError { code: "ABORTED".into(), message: error.message().to_owned() }));
                }
                done.call(error);
            }),
    );
    let (out, acknowledging, over) = (duplex.clone(), Rc::downgrade(channel), ended.clone());
    channel.on_data.replace(Some(Rc::new(move |stream, chunk| {
        if stream != BOX_STREAM_FROM_BOX || over.get() {
            return;
        }
        let bytes = chunk.len() as i64;
        if !out.push(chunk) {
            held.set(held.get() + bytes);
        } else if let Some(channel) = acknowledging.upgrade() {
            channel.consumed(bytes);
        }
    })));
    let (out, over) = (duplex.clone(), ended.clone());
    channel.on_eof.replace(Some(Rc::new(move |stream| {
        if stream == BOX_STREAM_FROM_BOX && !over.replace(true) {
            out.push_eof();
        }
    })));
    // The box sends `close` once both directions are done (or on failure); the host only closes to abort (destroy).
    // Buffered output is still delivered.
    let out = duplex.clone();
    channel.on_close.replace(Some(Rc::new(move |error| {
        if let Some(error) = error.filter(|error| error.code != BOX_DISCONNECTED && !ended.get()) {
            ended.set(true);
            out.destroy_with(error.clone().into());
            return;
        }
        if !ended.replace(true) {
            out.push_eof();
        }
        if out.readable_ended() {
            out.destroy();
            return;
        }
        let weak = out.downgrade();
        out.once_end(move || {
            if let Some(duplex) = weak.upgrade() {
                duplex.destroy();
            }
        });
    })));
    duplex
}

/// A process in the box. [`BoxProcess::output_offset`] is the detached-output offset reached so far (stdout + stderr
/// bytes, plus any `droppedBytes` an attach reported), for a later `attach`.
///
/// A detached process (`proc_id` set) whose channel is lost with the link (also before it opened, or when no link came
/// back in time to open it) emits `detached`, never `error`: the process may be running in the box.
pub struct RemoteBoxProcess {
    stdin: Writable,
    stdout: ChannelReadable,
    stderr: ChannelReadable,
    proc_id: Option<String>,
    pid: Cell<Option<i64>>,
    exit_code: Cell<Option<i64>>,
    signal_code: RefCell<Option<String>>,
    killed: Cell<bool>,
    output_offset: Cell<i64>,
    events: BoxProcessEvents,

    channel: RefCell<Option<Rc<MuxChannel>>>,
    done: Cell<bool>,
    /// `spawn` was emitted.
    spawned: Cell<bool>,
    pending_size: Cell<Option<(i64, i64)>>,
    pending_signals: RefCell<Vec<String>>,
    /// The abort was reported as `error`.
    aborted: Cell<bool>,
    /// The abort listener to take off when the process ends.
    abort: RefCell<Option<(AbortSignal, u64)>>,
}
impl RemoteBoxProcess {
    /// Opens `spec` (`exec` or `attach`) on the connection's current or next link. The link's callbacks keep the process
    /// alive while it runs, whether or not the caller holds it.
    pub fn new(connection: &LinkedBoxConnection, spec: BoxChannelSpec, proc_id: Option<String>, from_offset: i64, signal: Option<AbortSignal>) -> Rc<Self> {
        let opened: Deferred<Result<()>> = Deferred::new();
        let process = Rc::new_cyclic(|this: &Weak<Self>| {
            let credit = |this: &Weak<Self>| {
                let this = this.clone();
                move |bytes| {
                    if let Some(channel) = this.upgrade().and_then(|process| process.channel()) {
                        channel.consumed(bytes);
                    }
                }
            };
            let (sender, ready) = (this.clone(), opened.promise());
            let (ending, finishing) = (this.clone(), opened.promise());
            let stdin = Writable::new(
                WritableOptions::new()
                    .write(move |_, chunk, done| {
                        let (this, ready) = (sender.clone(), ready.clone());
                        rt::spawn(async move {
                            let ready = ready.await;
                            match this.upgrade().and_then(|process| process.channel()) {
                                Some(channel) if ready.is_ok() => send_then(channel, chunk, done),
                                _ => rt::next_tick(move || done.ok()),
                            }
                        })
                        .detach();
                    })
                    .final_(move |_, done| {
                        let (this, ready) = (ending.clone(), finishing.clone());
                        rt::spawn(async move {
                            if ready.await.is_ok()
                                && let Some(channel) = this.upgrade().and_then(|process| process.channel())
                            {
                                channel.send_eof(BOX_STREAM_TO_BOX);
                            }
                            rt::next_tick(move || done.ok());
                        })
                        .detach();
                    }),
            );
            RemoteBoxProcess {
                stdin,
                stdout: ChannelReadable::new(credit(this)),
                stderr: ChannelReadable::new(credit(this)),
                proc_id,
                pid: Cell::new(None),
                exit_code: Cell::new(None),
                signal_code: RefCell::default(),
                killed: Cell::new(false),
                output_offset: Cell::new(from_offset),
                events: BoxProcessEvents::new(),
                channel: RefCell::default(),
                done: Cell::new(false),
                spawned: Cell::new(false),
                pending_size: Cell::new(None),
                pending_signals: RefCell::default(),
                aborted: Cell::new(false),
                abort: RefCell::default(),
            }
        });
        if let Some(signal) = signal {
            // The signal outlives the process, which the link holds until it ended.
            let this = Rc::downgrade(&process);
            let on_abort = move || {
                let Some(process) = this.upgrade().filter(|process| !process.done.get()) else { return };
                process.aborted.set(true);
                process.kill(Some(SIGTERM));
                process.events.emit_error(&rt::abort::node_abort_error(None));
            };
            if signal.aborted() {
                rt::next_tick(on_abort);
            } else {
                let listener = signal.on_abort(move |_| on_abort());
                process.abort.replace(Some((signal, listener)));
            }
        }
        // With a link up it sends `open` now, ahead of whatever the caller asks for next; its events come later.
        let link = connection.wait_mux(now_ms().saturating_add(CHANNEL_OPEN_TIMEOUT_MS), None);
        rt::spawn(process.clone().start(link, spec, opened)).detach();
        process
    }

    fn channel(&self) -> Option<Rc<MuxChannel>> {
        self.channel.borrow().clone()
    }
    async fn start(self: Rc<Self>, link: Promise<Result<Rc<BoxMux>>>, spec: BoxChannelSpec, opened: Deferred<Result<()>>) {
        let channel = match link.await {
            Ok(mux) => mux.open(spec),
            Err(error) => {
                opened.reject(error.clone());
                return self.fail_or_detach(error);
            }
        };
        self.wire(&channel);
        if channel.opened.is_settled() {
            // The caller is still to listen.
            rt::promise::tick().await;
        }
        match channel.opened.clone().await {
            Ok(_) => {
                self.report_open();
                opened.resolve(Ok(()));
            }
            Err(error) => {
                self.fail_or_detach(error.clone());
                opened.reject(error);
            }
        }
    }
    /// Reports the open once. Frames that came in the same chunk as `opened` are handled before `channel.opened` calls
    /// back, so they call it too: a short process spawns before it exits.
    fn report_open(&self) {
        let Some(channel) = self.channel().filter(|_| !self.spawned.get()) else { return };
        let Some(Ok(info)) = channel.opened.peek() else { return };
        self.spawned.set(true);
        self.pid.set(info.pid);
        self.output_offset.set(self.output_offset.get() + info.dropped_bytes.unwrap_or(0));
        if let Some((cols, rows)) = self.pending_size.get() {
            channel.resize(cols, rows);
        }
        for name in self.pending_signals.take() {
            channel.signal(&name);
        }
        self.events.emit_spawn();
    }
    /// A failure before the channel opened: a lost link only detaches a detached process.
    fn fail_or_detach(&self, error: Error) {
        if self.proc_id.is_some() && error.code() == Some(BOX_DISCONNECTED) {
            return self.detach();
        }
        self.fail(error);
    }
    fn detach(&self) {
        if self.done.get() {
            return;
        }
        self.end();
        self.events.emit_detached();
    }
    fn wire(self: &Rc<Self>, channel: &Rc<MuxChannel>) {
        self.channel.replace(Some(channel.clone()));
        if channel.closed() {
            // It calls nothing back: `opened` tells.
            return;
        }
        let this = self.clone();
        channel.on_data.replace(Some(Rc::new(move |stream, chunk| {
            this.report_open();
            this.output_offset.set(this.output_offset.get() + chunk.len() as i64);
            if stream == BOX_STREAM_FROM_BOX {
                this.stdout.feed(chunk);
            } else if stream == BOX_STREAM_STDERR {
                this.stderr.feed(chunk);
            }
        })));
        let this = self.clone();
        channel.on_eof.replace(Some(Rc::new(move |stream| {
            this.report_open();
            if stream == BOX_STREAM_FROM_BOX {
                this.stdout.finish();
            } else if stream == BOX_STREAM_STDERR {
                this.stderr.finish();
            }
        })));
        let this = self.clone();
        channel.on_exit.replace(Some(Rc::new(move |code, signal| {
            this.report_open();
            this.finish_with(code, signal);
        })));
        let this = self.clone();
        channel.on_close.replace(Some(Rc::new(move |error| {
            this.report_open();
            if this.done.get() {
                return;
            }
            if let Some(error) = error.filter(|error| error.code != BOX_DISCONNECTED && error.code != "CLOSED") {
                return this.fail(error.clone().into());
            }
            // The link dropped (or the box gave up) before `exit`.
            if this.proc_id.is_some() {
                return this.detach();
            }
            this.end();
            this.signal_code.replace(Some("SIGHUP".into()));
            this.events.emit_exit(None, Some("SIGHUP"));
        })));
    }
    /// Nothing more comes from the box: no abort is reported from here on.
    fn end(&self) {
        self.done.set(true);
        if let Some((abort, listener)) = self.abort.take() {
            abort.off(listener);
        }
        self.stdout.finish();
        self.stderr.finish();
    }
    fn finish_with(&self, code: Option<i64>, signal: Option<&str>) {
        if self.done.get() {
            return;
        }
        self.exit_code.set(code);
        self.signal_code.replace(signal.map(str::to_owned));
        self.end();
        self.events.emit_exit(code, signal);
    }
    fn fail(&self, error: Error) {
        if self.done.get() {
            return;
        }
        self.end();
        // An aborted process already said why it ends; a listener taken with `once` is gone.
        if !self.aborted.get() {
            self.events.emit_error(&error);
        }
    }
}
impl BoxProcess for RemoteBoxProcess {
    fn stdin(&self) -> Writable {
        self.stdin.clone()
    }
    fn stdout(&self) -> Readable {
        self.stdout.stream.clone()
    }
    fn stderr(&self) -> Readable {
        self.stderr.stream.clone()
    }
    fn pid(&self) -> Option<i64> {
        self.pid.get()
    }
    fn proc_id(&self) -> Option<&str> {
        self.proc_id.as_deref()
    }
    fn exit_code(&self) -> Option<i64> {
        self.exit_code.get()
    }
    fn signal_code(&self) -> Option<String> {
        self.signal_code.borrow().clone()
    }
    fn killed(&self) -> bool {
        self.killed.get()
    }
    fn output_offset(&self) -> Option<i64> {
        Some(self.output_offset.get())
    }
    fn kill(&self, signal: Option<Signal>) -> bool {
        if self.done.get() {
            return false;
        }
        self.killed.set(true);
        let name = signal.unwrap_or(SIGTERM).name();
        match self.channel().filter(|_| self.pid.get().is_some()) {
            Some(channel) => channel.signal(name),
            None => self.pending_signals.borrow_mut().push(name.to_owned()),
        }
        true
    }
    fn resize(&self, cols: i64, rows: i64) {
        if self.done.get() {
            return;
        }
        match self.channel().filter(|_| self.pid.get().is_some()) {
            Some(channel) => channel.resize(cols, rows),
            None => self.pending_size.set(Some((cols, rows))),
        }
    }
    fn events(&self) -> &BoxProcessEvents {
        &self.events
    }
}

/// Someone waiting for a link.
struct Waiter {
    link: Deferred<Result<Rc<BoxMux>>>,
    timer: Timer,
    /// The abort listener to take off once settled.
    abort: Option<(AbortSignal, u64)>,
}

impl Waiter {
    fn cleanup(&self) {
        self.timer.clear();
        if let Some((signal, listener)) = &self.abort {
            signal.off(*listener);
        }
    }
}

/// Told of a watch by its id, and why the box did not restore it.
pub type OnWatchLost = Rc<dyn Fn(&str, &Error)>;

/// Options of [`LinkedBoxConnection::new`].
#[derive(Clone, Default)]
pub struct LinkedBoxConnectionOptions {
    /// Re-issue active `fs.watch` requests on every new link (default false).
    pub replay: Option<bool>,
    /// A new link's box failed to restore this watch, which is asked for again until it does. Told once per link.
    pub on_watch_lost: Option<OnWatchLost>,
}

/// The connection to one box, whatever its link is right now.
pub struct LinkedBoxConnection {
    this: Weak<LinkedBoxConnection>,
    box_id: String,
    info: RefCell<LinkInfo>,
    mux: RefCell<Option<Rc<BoxMux>>>,
    /// By number, in the order they came.
    waiters: RefCell<IndexMap<u64, Waiter>>,
    next_waiter: Cell<u64>,
    events: RefCell<IndexMap<String, Emitter<Value>>>,
    status: Emitter<bool>,
    any_event: Emitter<(String, Value)>,
    /// Active `fs.watch` params by `watchId`.
    watches: RefCell<IndexMap<String, Value>>,
    /// Those of `watches` the box may not have, from a new link until it answered for them.
    unrestored: RefCell<IndexSet<String>>,
    /// Counts the links attached: a watch is restored for the latest one only, also when a relay socket's one mux is attached again.
    attachments: Cell<u64>,
    replay: bool,
    on_watch_lost: Option<OnWatchLost>,
}
impl LinkedBoxConnection {
    /// A connection without a link yet.
    pub fn new(box_id: &str, info: LinkInfo, options: LinkedBoxConnectionOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| LinkedBoxConnection {
            this: this.clone(),
            box_id: box_id.to_owned(),
            info: RefCell::new(info),
            mux: RefCell::default(),
            waiters: RefCell::default(),
            next_waiter: Cell::new(0),
            events: RefCell::default(),
            status: Emitter::new(),
            any_event: Emitter::new(),
            watches: RefCell::default(),
            unrestored: RefCell::default(),
            attachments: Cell::new(0),
            replay: options.replay.unwrap_or(false),
            on_watch_lost: options.on_watch_lost,
        })
    }

    /// Whether `mux` is the link this connection is attached to.
    pub fn current_link_is(&self, mux: &Rc<BoxMux>) -> bool {
        self.mux.borrow().as_ref().is_some_and(|current| Rc::ptr_eq(current, mux))
    }
    /// The live mux, if any (the relay passes channels through it).
    pub fn current_mux(&self) -> Option<Rc<BoxMux>> {
        self.mux.borrow().clone().filter(|mux| !mux.is_shut_down())
    }
    /// A link is up. `replay` re-issues active watches on it (`None`: as [`LinkedBoxConnectionOptions`] said).
    pub fn attach_link(&self, mux: &Rc<BoxMux>, info: LinkInfo, replay: Option<bool>) {
        self.mux.replace(Some(mux.clone()));
        self.info.replace(info);
        for (_, waiter) in self.waiters.take() {
            waiter.cleanup();
            waiter.link.resolve(Ok(mux.clone()));
        }
        self.status.emit(&true);
        if replay.unwrap_or(self.replay) {
            self.unrestored.borrow_mut().extend(self.watches.borrow().keys().cloned());
        }
        let unrestored = self.unrestored.borrow().clone();
        for watch_id in unrestored {
            self.restore_watch(mux, watch_id);
        }
    }
    /// Update what the latest hello said without a reconnect.
    pub fn update_info(&self, info: LinkInfo) {
        self.info.replace(info);
    }
    /// The link dropped. With `mux`, only when it is still the current link.
    pub fn detach_link(&self, mux: Option<&Rc<BoxMux>>) {
        if mux.is_some_and(|mux| !self.current_link_is(mux)) {
            return;
        }
        let gone = self.mux.take();
        if gone.is_none() {
            return;
        }
        self.status.emit(&false);
    }

    /// The watch's params while the link of `attachment` is the live one and the box may not have the watch.
    fn wanted_watch(&self, attachment: u64, watch_id: &str) -> Option<Value> {
        let live = self.current_mux().is_some() && self.attachments.get() == attachment;
        let wanted = live && self.unrestored.borrow().contains(watch_id);
        self.watches.borrow().get(watch_id).filter(|_| wanted).cloned()
    }
    /// Ask for the watch until the box has it, the link is gone or nobody wants it. The first request is sent from this call.
    fn restore_watch(&self, mux: &Rc<BoxMux>, watch_id: String) {
        let ask = |mux: &Rc<BoxMux>, params| mux.request("fs.watch", params, MuxRequestOptions { timeout_ms: DEFAULT_REQUEST_TIMEOUT_MS, signal: None });
        let attachment = self.attachments.get();
        let Some(params) = self.wanted_watch(attachment, &watch_id) else { return };
        let (this, mux, mut asked) = (self.this.clone(), mux.clone(), ask(mux, params));
        rt::spawn(async move {
            let mut pause = WATCH_RETRY_MIN_MS;
            loop {
                let answer = asked.await;
                let Some(connection) = this.upgrade().filter(|this| this.wanted_watch(attachment, &watch_id).is_some()) else { return };
                let Err(error) = answer else {
                    connection.unrestored.borrow_mut().shift_remove(&watch_id);
                    return;
                };
                if pause == WATCH_RETRY_MIN_MS
                    && let Some(on_watch_lost) = &connection.on_watch_lost
                {
                    on_watch_lost(&watch_id, &error);
                }
                drop(connection);
                rt::time::sleep(pause).await;
                pause = (pause * 2).min(WATCH_RETRY_MAX_MS);
                let Some(params) = this.upgrade().and_then(|this| this.wanted_watch(attachment, &watch_id)) else { return };
                asked = ask(&mux, params);
            }
        })
        .detach();
    }

    /// Feed a box event (from the mux's `on_event`).
    pub fn emit_event(&self, name: &str, data: &Value) {
        if name == BOX_NICS_EVENT
            && let Some(nics) = data.get("nics").and_then(parse_box_nics)
        {
            self.info.borrow_mut().nics = Some(nics);
        }
        let listeners = self.events.borrow().get(name).cloned();
        if let Some(listeners) = listeners {
            listeners.emit(data);
        }
        if self.any_event.listener_count() > 0 {
            self.any_event.emit(&(name.to_owned(), data.clone()));
        }
    }
    /// Every event, for the relay: `listener(name, data)`.
    pub fn on_any_event(&self, listener: Rc<dyn Fn(&str, &Value)>) -> Subscription {
        self.any_event.on(move |(name, data)| listener(name, data))
    }

    /// Wait for a link until `deadline` (epoch ms). Waits from this call on, polled or not.
    pub fn wait_mux(&self, deadline: i64, signal: Option<AbortSignal>) -> Promise<Result<Rc<BoxMux>>> {
        if let Some(current) = self.current_mux() {
            return Promise::resolved(Ok(current));
        }
        let aborted = || Error::from(BoxError::new("ABORTED", "Aborted"));
        if signal.as_ref().is_some_and(AbortSignal::aborted) {
            return Promise::resolved(Err(aborted()));
        }
        let id = self.next_waiter.get();
        self.next_waiter.set(id + 1);
        let link = Deferred::new();
        let promise = link.promise();
        // Each settles the waiter, whether or not the connection is still there.
        let give_up = |error: Error| {
            let (this, link) = (self.this.clone(), link.clone());
            move || {
                if let Some(waiter) = this.upgrade().and_then(|this| this.waiters.borrow_mut().shift_remove(&id)) {
                    waiter.cleanup();
                }
                link.reject(error.clone());
            }
        };
        let late = give_up(BoxError::new(BOX_DISCONNECTED, format!("Box {} did not reconnect in time", self.box_id)).into());
        let timer = rt::time::set_timeout((deadline - now_ms()).max(0), late);
        let abort = signal.map(|signal| {
            let on_abort = give_up(aborted());
            let listener = signal.on_abort(move |_| on_abort());
            (signal, listener)
        });
        self.waiters.borrow_mut().insert(id, Waiter { link, timer, abort });
        promise
    }
    /// Fail every waiter (the connection is being thrown away).
    pub fn reject_waiters(&self, error: Error) {
        for (_, waiter) in self.waiters.take() {
            waiter.cleanup();
            waiter.link.reject(error.clone());
        }
    }
    /// Internal: open a channel on the current (or next) link.
    pub async fn open_mux_channel(&self, spec: BoxChannelSpec, timeout_ms: i64) -> Result<Rc<MuxChannel>> {
        let mux = self.wait_mux(now_ms().saturating_add(timeout_ms), None).await?;
        Ok(mux.open(spec))
    }

    fn track(&self, method: &str, params: &Value) {
        let watch_id = || params.get("watchId").map_or_else(|| "undefined".to_owned(), rt::json::string);
        match method {
            "fs.watch" => drop(self.watches.borrow_mut().insert(watch_id(), params.clone())),
            "fs.unwatch" => drop(self.watches.borrow_mut().shift_remove(&watch_id())),
            _ => return,
        }
        self.unrestored.borrow_mut().shift_remove(&watch_id());
    }

    /// A download channel (file-read, tar-read): stream 1 as a Readable; errors on a failed close. A `file-read` with a
    /// `length` never yields more than `length` bytes: a box that sends more ends the stream with an error instead of
    /// growing the host's buffers.
    async fn open_download(&self, spec: BoxChannelSpec, signal: Option<AbortSignal>) -> Result<Readable> {
        let limit = match &spec {
            BoxChannelSpec::FileRead { length, .. } => *length,
            _ => None,
        };
        let channel = self.open_mux_channel(spec, CHANNEL_OPEN_TIMEOUT_MS).await?;
        let crediting = channel.clone();
        let readable = Rc::new(ChannelReadable::new(move |bytes| crediting.consumed(bytes)));
        let stream = readable.stream.clone();
        let got_eof: Rc<Cell<bool>> = Rc::default();
        let returned: Rc<Cell<bool>> = Rc::default();
        // A failing close that came before the caller held the stream (with `opened`).
        let early: Rc<RefCell<Option<BoxError>>> = Rc::default();
        let received = Cell::new(0);
        let (this, out, held, failed) = (Rc::downgrade(&channel), readable.clone(), returned.clone(), early.clone());
        channel.on_data.replace(Some(Rc::new(move |stream, chunk| {
            if stream != BOX_STREAM_FROM_BOX {
                return;
            }
            received.set(received.get() + chunk.len() as i64);
            if let Some(limit) = limit.filter(|limit| received.get() > *limit) {
                let error = BoxError::new("TOO_LONG", format!("The box sent more than the {limit} bytes asked for"));
                if let Some(channel) = this.upgrade() {
                    channel.close(Some(BoxRpcError { code: error.code.clone(), message: error.message.clone() }));
                }
                if held.get() {
                    out.stream.destroy_with(error.into());
                } else {
                    failed.replace(Some(error));
                    out.stream.destroy();
                }
                return;
            }
            out.feed(chunk);
        })));
        let ended = got_eof.clone();
        channel.on_eof.replace(Some(Rc::new(move |stream| {
            if stream == BOX_STREAM_FROM_BOX {
                ended.set(true);
            }
        })));
        let (held, failed) = (returned.clone(), early.clone());
        channel.on_close.replace(Some(Rc::new(move |error| {
            if got_eof.get() && error.is_none() {
                readable.finish();
            } else if !held.get() {
                // Before the caller holds the stream the failure surfaces through `opened` (or, if `opened` came first,
                // from this call).
                if failed.borrow().is_none() {
                    failed.replace(error.cloned());
                }
                readable.stream.destroy();
            } else {
                readable.stream.destroy_with(error.cloned().unwrap_or_else(disconnected_error).into());
            }
        })));
        let closing = channel.clone();
        stream.once_close(move || closing.close(None));
        if let Some(signal) = signal {
            let aborting = stream.clone();
            let listener = signal.on_abort(move |_| aborting.destroy_with(BoxError::new("ABORTED", "Aborted").into()));
            stream.once_close(move || signal.off(listener));
        }
        if let Err(error) = channel.opened.clone().await {
            stream.destroy();
            return Err(error);
        }
        if let Some(error) = early.take() {
            return Err(error.into());
        }
        returned.set(true);
        Ok(stream)
    }

    /// An upload channel (file-write, tar-write): resolves on eof(1)+close, rejects on a failed close.
    async fn upload(&self, spec: BoxChannelSpec, source: Readable) -> Result<()> {
        // Take hold of the source right away: a child process's stdout that has no reader when the child exits is
        // drained and discarded.
        let staged = PassThrough::new();
        let failing = staged.clone();
        source.once_error(move |error| failing.destroy_with(error.clone()));
        source.pipe(&staged);
        // A source that fails before the channel opened is told below.
        let quiet = staged.on_error(|_| {});
        let give_up = |error: Error| {
            source.destroy();
            staged.destroy();
            Err(error)
        };
        let channel = match self.open_mux_channel(spec, CHANNEL_OPEN_TIMEOUT_MS).await {
            Ok(channel) => channel,
            Err(error) => return give_up(error),
        };
        let done: Deferred<Result<()>> = Deferred::new();
        let committed: Rc<Cell<bool>> = Rc::default();
        let confirmed = committed.clone();
        channel.on_eof.replace(Some(Rc::new(move |stream| {
            if stream == BOX_STREAM_FROM_BOX {
                confirmed.set(true);
            }
        })));
        let closed = done.clone();
        channel.on_close.replace(Some(Rc::new(move |error| {
            closed.resolve(if committed.get() && error.is_none() {
                Ok(())
            } else {
                Err(error.cloned().unwrap_or_else(|| BoxError::new("WRITE_FAILED", "The box closed the upload without committing it")).into())
            });
        })));
        if let Err(error) = channel.opened.clone().await {
            return give_up(error);
        }
        let sink = channel_writable(&channel);
        let failed = done.clone();
        let source_failed = move |error: &Error| {
            // Nothing was committed: the box drops its temp file on close.
            channel.close(Some(BoxRpcError { code: "SOURCE_FAILED".into(), message: error.message().to_owned() }));
            failed.reject(error.clone());
        };
        if let Some(error) = staged.errored() {
            source_failed(&error);
            return give_up(error);
        }
        staged.once_error(source_failed);
        quiet.off();
        staged.pipe(&sink);
        if let Err(error) = done.promise().await {
            staged.unpipe(&sink);
            return give_up(error);
        }
        Ok(())
    }
}

/// What [`LinkedBoxConnection::forward_to_host`] listens with.
struct HostForward {
    servers: Vec<Server>,
    host_port: u16,
    box_port: u16,
    sockets: Rc<RefCell<Vec<Socket>>>,
}
#[async_trait(?Send)]
impl BoxHostForward for HostForward {
    fn host_port(&self) -> u16 {
        self.host_port
    }
    fn box_port(&self) -> u16 {
        self.box_port
    }
    async fn close(&self) -> Result<()> {
        let sockets = self.sockets.borrow().clone();
        for socket in sockets {
            socket.destroy();
        }
        // Both stop listening at once: a client let in later would keep its server open.
        let closing: Vec<_> = self.servers.iter().map(Server::close).collect();
        for closed in closing {
            let _ = closed.await;
        }
        Ok(())
    }
}
#[async_trait(?Send)]
impl BoxConnection for LinkedBoxConnection {
    fn box_id(&self) -> &str {
        &self.box_id
    }
    fn sys(&self) -> Rc<BoxSysInfo> {
        self.info.borrow().sys.clone()
    }
    fn paths(&self) -> BoxPathMap {
        self.info.borrow().paths.clone()
    }
    fn connected(&self) -> bool {
        self.current_mux().is_some()
    }
    fn agent_version(&self) -> String {
        self.info.borrow().agent_version.clone()
    }
    fn capabilities(&self) -> Vec<BoxAgentCapability> {
        self.info.borrow().capabilities.clone().unwrap_or_default()
    }
    fn ssh_host_key(&self) -> Option<String> {
        self.info.borrow().ssh_host_key.clone()
    }
    fn nics(&self) -> Option<Vec<BoxNic>> {
        self.info.borrow().nics.clone()
    }
    fn detached_procs(&self) -> Vec<BoxDetachedProcInfo> {
        self.info.borrow().procs.clone()
    }
    async fn request_raw(&self, method: &str, params: Value, options: BoxRequestOptions) -> Result<Value> {
        let timeout_ms = options.timeout_ms.unwrap_or(DEFAULT_REQUEST_TIMEOUT_MS);
        let deadline = now_ms().saturating_add(timeout_ms);
        // An unwatch ends the replayed watch at once, reached or not: a request that cannot get to the box now must not
        // see the watch re-created on the next link (a dropped link ends every box-side watch anyway).
        if method == "fs.unwatch" {
            self.track(method, &params);
        }
        let mux = self.wait_mux(deadline, options.signal.clone()).await?;
        let options = MuxRequestOptions { timeout_ms: (deadline - now_ms()).max(1), signal: options.signal };
        let result = mux.request(method, params.clone(), options).await?;
        self.track(method, &params);
        Ok(result)
    }
    fn exec(&self, options: BoxExecOptions) -> Result<Rc<dyn BoxProcess>> {
        let proc_id = options.detach.as_ref().map(|detach| detach.proc_id.clone());
        let spec = BoxChannelSpec::Exec(BoxExecSpec {
            command: options.command,
            args: options.args,
            cwd: options.cwd,
            env: options.env,
            env_unset: options.env_unset,
            pty: options.pty,
            detach: options.detach,
            shell: options.shell,
            session: options.session,
        });
        Ok(RemoteBoxProcess::new(self, spec, proc_id, 0, options.signal))
    }
    fn attach(&self, proc_id: &str, from_offset: i64) -> Result<Rc<dyn BoxProcess>> {
        let spec = BoxChannelSpec::Attach { proc_id: proc_id.to_owned(), from_offset };
        Ok(RemoteBoxProcess::new(self, spec, Some(proc_id.to_owned()), from_offset, None))
    }
    async fn open_tcp(&self, port: u16, host: Option<&str>) -> Result<Duplex> {
        self.open_channel(BoxChannelSpec::Tcp { host: host.map(str::to_owned), port }).await
    }
    async fn forward_to_host(&self, box_port: u16, options: BoxForwardToHostOptions) -> Result<Rc<dyn BoxHostForward>> {
        let Some(connection) = self.this.upgrade() else { return Err(disconnected_error().into()) };
        let sockets: Rc<RefCell<Vec<Socket>>> = Rc::default();
        let open = sockets.clone();
        let on_client = move |client: &Socket| {
            open.borrow_mut().push(client.clone());
            let (all, weak) = (open.clone(), client.downgrade());
            client.once_close(move || {
                if let Some(client) = weak.upgrade() {
                    all.borrow_mut().retain(|socket| !socket.ptr_eq(&client));
                }
            });
            // A reset, also before the channel opened: `close` follows and does the rest.
            client.on_error(|_| {});
            client.pause();
            let (connection, client) = (connection.clone(), client.clone());
            rt::spawn(async move {
                let Ok(upstream) = connection.open_tcp(box_port, None).await else { return client.destroy() };
                if client.destroyed() {
                    return upstream.destroy();
                }
                client.pipe(&upstream).pipe(&client);
                client.resume();
                let peer = client.clone();
                upstream.on_error(move |_| peer.destroy());
                let peer = upstream.clone();
                client.once_close(move || peer.destroy());
                upstream.once_close(move || client.end());
            })
            .detach();
        };
        let servers = listen_on_loopback(options.host_port.unwrap_or(0), Rc::new(on_client)).await?;
        Ok(Rc::new(HostForward { host_port: servers[0].port(), box_port, servers, sockets }))
    }
    async fn open_channel(&self, spec: BoxChannelSpec) -> Result<Duplex> {
        let channel = self.open_mux_channel(spec, CHANNEL_OPEN_TIMEOUT_MS).await?;
        let duplex = channel_duplex(&channel);
        // `opened` and a failing `close` can arrive together, before the caller holds the duplex (and its error
        // listener): keep the error to throw it.
        let early: Rc<RefCell<Option<BoxError>>> = Rc::default();
        let on_close = channel.on_close.borrow().clone();
        let (failed, next) = (early.clone(), on_close.clone());
        channel.on_close.replace(Some(Rc::new(move |error| {
            if let Some(error) = error.filter(|error| error.code != BOX_DISCONNECTED && failed.borrow().is_none()) {
                failed.replace(Some(error.clone()));
            }
            if let Some(next) = &next {
                next(error);
            }
        })));
        let quiet = duplex.on_error(|_| {});
        if let Err(error) = channel.opened.clone().await {
            duplex.destroy();
            return Err(error);
        }
        if let Some(error) = early.take() {
            duplex.destroy();
            return Err(error.into());
        }
        if !channel.closed() {
            channel.on_close.replace(on_close);
        }
        quiet.off();
        Ok(duplex)
    }
    /// With a `length` it never yields more than `length` bytes: a box that sends more ends the stream with `TOO_LONG`
    /// instead of growing the host's buffers.
    async fn read_file(&self, path: &str, options: BoxReadFileOptions) -> Result<Readable> {
        self.open_download(BoxChannelSpec::FileRead { path: path.to_owned(), offset: options.offset, length: options.length }, options.signal).await
    }
    async fn write_file(&self, path: &str, data: BoxFileData, options: BoxWriteFileOptions) -> Result<()> {
        let source = match data {
            BoxFileData::Stream(stream) => stream,
            BoxFileData::Bytes(bytes) => Readable::from_chunks([bytes]),
            BoxFileData::Text(text) => Readable::from_chunks([Bytes::from(text)]),
        };
        self.upload(BoxChannelSpec::FileWrite { path: path.to_owned(), mode: options.mode, mkdirs: options.mkdirs, append: None }, source).await
    }
    async fn read_tar(&self, path: &str, options: BoxReadTarOptions) -> Result<Readable> {
        self.open_download(BoxChannelSpec::TarRead { path: path.to_owned(), exclude: options.exclude }, None).await
    }
    async fn write_tar(&self, path: &str, tar: Readable, options: BoxWriteTarOptions) -> Result<()> {
        self.upload(BoxChannelSpec::TarWrite { path: path.to_owned(), compression: options.compression }, tar).await
    }
    fn on_event(&self, name: &str, listener: Rc<dyn Fn(&Value)>) -> Subscription {
        let emitter = self.events.borrow_mut().entry(name.to_owned()).or_default().clone();
        emitter.on(move |data| listener(data))
    }
    fn on_status(&self, listener: Rc<dyn Fn(bool)>) -> Subscription {
        self.status.on(move |connected| listener(*connected))
    }
}

#[cfg(test)]
#[path = "connection_test.rs"]
mod connection_test;
