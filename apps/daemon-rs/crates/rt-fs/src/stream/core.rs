//! Node's stream state machine (`lib/internal/streams/{readable,writable,destroy}.js`), one object
//! for both sides. Flag names are Node's.
use super::Callback;
use super::errors::*;
use crate::string_decoder::StringDecoder;
use bytes::Bytes;
use rt_core::events::Subscription;
use rt_core::tick::uncaught;
use rt_core::promise::after_microtasks;
use rt_core::{Error, next_tick};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::rc::Rc;

pub(crate) const DEFAULT_HWM: usize = 64 * 1024;
pub(crate) const DEFAULT_OBJECT_HWM: usize = 16;

pub(crate) struct Flags(Cell<u64>);
impl Flags {
    pub fn has(&self, f: u64) -> bool {
        self.0.get() & f != 0
    }
    /// `(state & mask) === value`.
    fn is(&self, mask: u64, value: u64) -> bool {
        self.0.get() & mask == value
    }
    pub fn set(&self, f: u64) {
        self.0.set(self.0.get() | f);
    }
    pub fn clear(&self, f: u64) {
        self.0.set(self.0.get() & !f);
    }
}

// Both sides.
pub(crate) const OBJECT_MODE: u64 = 1 << 0;
pub(crate) const ERROR_EMITTED: u64 = 1 << 1;
pub(crate) const AUTO_DESTROY: u64 = 1 << 2;
pub(crate) const EMIT_CLOSE: u64 = 1 << 3;
pub(crate) const DESTROYED: u64 = 1 << 4;
pub(crate) const CLOSED: u64 = 1 << 5;
pub(crate) const CLOSE_EMITTED: u64 = 1 << 6;
pub(crate) const ERRORED: u64 = 1 << 7;
pub(crate) const CONSTRUCTED: u64 = 1 << 8;
const SYNC: u64 = 1 << 9;
pub(crate) const ENDED: u64 = 1 << 10;
/// `readable: false` / `writable: false` given to a duplex.
pub(crate) const SIDE_OFF: u64 = 1 << 11;
// Readable.
pub(crate) const END_EMITTED: u64 = 1 << 12;
const END_SCHEDULED: u64 = 1 << 13;
const READING: u64 = 1 << 14;
const NEED_READABLE: u64 = 1 << 15;
const EMITTED_READABLE: u64 = 1 << 16;
const READABLE_LISTENING: u64 = 1 << 17;
pub(crate) const RESUME_SCHEDULED: u64 = 1 << 18;
const MULTI_AWAIT_DRAIN: u64 = 1 << 19;
pub(crate) const READING_MORE: u64 = 1 << 20;
pub(crate) const DATA_EMITTED: u64 = 1 << 21;
pub(crate) const HAS_FLOWING: u64 = 1 << 22;
pub(crate) const FLOWING: u64 = 1 << 23;
const HAS_PAUSED: u64 = 1 << 24;
const PAUSED: u64 = 1 << 25;
const DATA_LISTENING: u64 = 1 << 26;
const EOF_READABLE_PENDING: u64 = 1 << 27;
// Writable.
const FINAL_CALLED: u64 = 1 << 32;
const NEED_DRAIN: u64 = 1 << 33;
pub(crate) const ENDING: u64 = 1 << 34;
pub(crate) const FINISHED: u64 = 1 << 35;
const WRITING: u64 = 1 << 36;
const BUFFER_PROCESSING: u64 = 1 << 37;
const PREFINISHED: u64 = 1 << 38;
const CORKED: u64 = 1 << 39;
const EXPECT_WRITE_CB: u64 = 1 << 40;
const AFTER_WRITE_PENDING: u64 = 1 << 41;
/// 'close' comes from a handle that is closed: after the loop turned.
pub(crate) const HANDLE_CLOSE: u64 = 1 << 42;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Ev {
    Data,
    End,
    Readable,
    Pause,
    Resume,
    Drain,
    Finish,
    Pipe,
    Unpipe,
    Error,
    Close,
    Open,
    Ready,
    Constructed,
    DestroyReady,
    IoDone,
}
const EVENTS: usize = Ev::IoDone as usize + 1;

pub(crate) enum Payload<'a> {
    None,
    Data(&'a Bytes),
    Error(&'a Error),
    /// The source, and for `unpipe` whether a listener already took it (`unpipeInfo.hasUnpiped`).
    Pipe(&'a Rc<Core>, &'a Cell<bool>),
}
type ListenerFn = Rc<dyn Fn(&Payload)>;
#[derive(Clone)]
struct Listener {
    id: u64,
    once: bool,
    f: ListenerFn,
}

pub(crate) type Cb = Box<dyn FnOnce(Option<Error>)>;
type ReadFn = Rc<dyn Fn(&Rc<Core>, usize)>;
type WriteFn = Rc<dyn Fn(&Rc<Core>, Bytes, Cb)>;
type WritevFn = Rc<dyn Fn(&Rc<Core>, Vec<Bytes>, Cb)>;
type CbFn = Rc<dyn Fn(&Rc<Core>, Cb)>;
pub(crate) type DestroyFn = Rc<dyn Fn(&Rc<Core>, Option<Error>, Cb)>;

/// `_read`, `_write`, … as given to the constructor.
#[derive(Default)]
pub(crate) struct Methods {
    pub read: Option<ReadFn>,
    pub write: Option<WriteFn>,
    pub writev: Option<WritevFn>,
    pub final_: Option<CbFn>,
    pub destroy: Option<DestroyFn>,
    pub construct: Option<CbFn>,
}

pub(crate) struct RState {
    pub f: Flags,
    pub hwm: Cell<usize>,
    buffer: RefCell<VecDeque<Bytes>>,
    pub length: Cell<usize>,
    pub decoder: RefCell<Option<StringDecoder>>,
    pub errored: RefCell<Option<Error>>,
    pipes: RefCell<Vec<Rc<Core>>>,
    await_drain: RefCell<Vec<Rc<Core>>>,
}
pub(crate) struct WState {
    pub f: Flags,
    pub hwm: Cell<usize>,
    buffered: RefCell<VecDeque<(Bytes, Option<Cb>)>>,
    pub length: Cell<usize>,
    pub errored: RefCell<Option<Error>>,
    corked: Cell<u32>,
    writelen: Cell<usize>,
    write_cb: RefCell<Option<Cb>>,
    pub pendingcb: Cell<i64>,
    on_finished: RefCell<Vec<Cb>>,
}

/// The options both sides share.
#[derive(Clone, Copy)]
pub(crate) struct SideOptions {
    pub object_mode: bool,
    pub hwm: Option<usize>,
    pub emit_close: bool,
    pub auto_destroy: bool,
    pub off: bool,
}
impl SideOptions {
    fn flags(&self) -> u64 {
        let mut f = SYNC | CONSTRUCTED;
        for (on, bit) in [
            (self.object_mode, OBJECT_MODE),
            (self.emit_close, EMIT_CLOSE),
            (self.auto_destroy, AUTO_DESTROY),
            (self.off, SIDE_OFF | ENDED),
        ] {
            if on {
                f |= bit;
            }
        }
        f
    }
    fn high_water_mark(&self) -> usize {
        self.hwm.unwrap_or(if self.object_mode { DEFAULT_OBJECT_HWM } else { DEFAULT_HWM })
    }
}

/// The write side of a stream that is not built on `Writable`: Node's `http.OutgoingMessage`. Each method is the
/// property or call of the same name; the message says `drain`, `finish`, `close` and `error` itself.
pub trait LegacyWritable {
    fn write(&self, chunk: Bytes, done: Option<Callback>) -> bool;
    fn end(&self, chunk: Option<Bytes>, done: Option<Callback>);
    fn destroy(&self, error: Option<Error>);
    /// What `pipeline` calls instead of `destroy`: `abort()` for a client request.
    fn abort(&self, error: Option<Error>) {
        self.destroy(error);
    }
    /// It says `close` after `finish` (a server response); a client request need not.
    fn will_emit_close(&self) -> bool;
    fn cork(&self);
    fn uncork(&self);
    fn destroyed(&self) -> bool;
    fn closed(&self) -> bool;
    fn errored(&self) -> Option<Error>;
    fn writable(&self) -> bool;
    fn writable_ended(&self) -> bool;
    fn writable_finished(&self) -> bool;
    fn writable_need_drain(&self) -> bool;
    fn writable_length(&self) -> usize;
    fn writable_high_water_mark(&self) -> usize;
}

pub(crate) struct Core {
    pub r: Option<RState>,
    pub w: Option<WState>,
    pub legacy: Option<Rc<dyn LegacyWritable>>,
    /// Runs before `pipeline` or a loop left early destroys the stream; true when it did that itself.
    pub before_destroyer: RefCell<Option<Rc<dyn Fn() -> bool>>>,
    pub allow_half_open: Cell<bool>,
    methods: RefCell<Methods>,
    listeners: [RefCell<Vec<Listener>>; EVENTS],
    next_id: Cell<u64>,
}

fn add(c: &Cell<usize>, n: usize) {
    c.set(c.get() + n);
}
fn sub(c: &Cell<usize>, n: usize) {
    c.set(c.get().saturating_sub(n));
}

impl Core {
    pub fn new(r: Option<SideOptions>, w: Option<SideOptions>, methods: Methods) -> Rc<Self> {
        let r = r.map(|o| RState {
            f: Flags(Cell::new(o.flags() | if o.off { END_EMITTED } else { 0 })),
            hwm: Cell::new(o.high_water_mark()),
            buffer: RefCell::default(),
            length: Cell::new(0),
            decoder: RefCell::default(),
            errored: RefCell::default(),
            pipes: RefCell::default(),
            await_drain: RefCell::default(),
        });
        let w = w.map(|o| WState {
            f: Flags(Cell::new(o.flags() | if o.off { ENDING | FINISHED } else { 0 })),
            hwm: Cell::new(o.high_water_mark()),
            buffered: RefCell::default(),
            length: Cell::new(0),
            errored: RefCell::default(),
            corked: Cell::new(0),
            writelen: Cell::new(0),
            write_cb: RefCell::default(),
            pendingcb: Cell::new(0),
            on_finished: RefCell::default(),
        });
        let constructs = methods.construct.is_some();
        let core = Rc::new(Self {
            r,
            w,
            legacy: None,
            before_destroyer: RefCell::default(),
            allow_half_open: Cell::new(true),
            methods: RefCell::new(methods),
            listeners: std::array::from_fn(|_| RefCell::default()),
            next_id: Cell::new(0),
        });
        if constructs {
            core.construct();
        }
        core
    }
    pub fn new_legacy(message: Rc<dyn LegacyWritable>) -> Rc<Self> {
        Rc::new(Self {
            r: None,
            w: None,
            legacy: Some(message),
            before_destroyer: RefCell::default(),
            allow_half_open: Cell::new(true),
            methods: RefCell::default(),
            listeners: std::array::from_fn(|_| RefCell::default()),
            next_id: Cell::new(0),
        })
    }
    /// Sets `_destroy` on a stream already built.
    pub fn set_destroy(&self, f: DestroyFn) {
        self.methods.borrow_mut().destroy = Some(f);
    }
    /// Node's `_readableState.sync = false` for a transform.
    pub fn clear_read_sync(&self) {
        if let Some(r) = &self.r {
            r.f.clear(SYNC);
        }
    }

    // --- state both sides answer for -------------------------------------------------------------
    pub fn any(&self, flag: u64) -> bool {
        self.r.as_ref().is_some_and(|r| r.f.has(flag)) || self.w.as_ref().is_some_and(|w| w.f.has(flag))
    }
    pub(crate) fn set_both(&self, flag: u64) {
        if let Some(r) = &self.r {
            r.f.set(flag);
        }
        if let Some(w) = &self.w {
            w.f.set(flag);
        }
    }
    fn clear_both(&self, flag: u64) {
        if let Some(r) = &self.r {
            r.f.clear(flag);
        }
        if let Some(w) = &self.w {
            w.f.clear(flag);
        }
    }
    /// `writableState || readableState`.
    pub fn main_has(&self, flag: u64) -> bool {
        match (&self.w, &self.r) {
            (Some(w), _) => w.f.has(flag),
            (None, Some(r)) => r.f.has(flag),
            _ => false,
        }
    }
    pub fn destroyed(&self) -> bool {
        self.legacy.as_ref().map_or_else(|| self.any(DESTROYED), |m| m.destroyed())
    }
    pub fn closed(&self) -> bool {
        self.legacy.as_ref().map_or_else(|| self.any(CLOSED), |m| m.closed())
    }
    pub fn errored(&self) -> Option<Error> {
        if let Some(m) = &self.legacy {
            return m.errored();
        }
        let of = |e: &RefCell<Option<Error>>| e.borrow().clone();
        self.w.as_ref().and_then(|w| of(&w.errored)).or_else(|| self.r.as_ref().and_then(|r| of(&r.errored)))
    }
    /// `stream.readable`; `None` where the property does not exist.
    pub fn readable(&self) -> Option<bool> {
        self.r.as_ref().map(|r| !r.f.has(SIDE_OFF | DESTROYED | ERROR_EMITTED | END_EMITTED))
    }
    /// `stream.writable`; `None` where the property does not exist.
    pub fn writable(&self) -> Option<bool> {
        if let Some(m) = &self.legacy {
            return Some(m.writable());
        }
        self.w.as_ref().map(|w| !w.f.has(SIDE_OFF | ENDING | ENDED | DESTROYED | ERRORED))
    }

    // --- listeners -------------------------------------------------------------------------------
    pub fn listener_count(&self, ev: Ev) -> usize {
        self.listeners[ev as usize].borrow().len()
    }
    fn insert(self: &Rc<Self>, ev: Ev, once: bool, front: bool, f: ListenerFn) -> u64 {
        let id = self.next_id.get();
        self.next_id.set(id + 1);
        let mut l = self.listeners[ev as usize].borrow_mut();
        let at = if front { 0 } else { l.len() };
        l.insert(at, Listener { id, once, f });
        id
    }
    fn subscription(self: &Rc<Self>, ev: Ev, id: u64) -> Subscription {
        let core = Rc::downgrade(self);
        Subscription::new(move || {
            if let Some(c) = core.upgrade() {
                c.off(ev, id);
            }
        })
    }
    /// `prependListener`.
    pub fn prepend(self: &Rc<Self>, ev: Ev, f: impl Fn(&Payload) + 'static) -> Subscription {
        let id = self.insert(ev, false, true, Rc::new(f));
        self.subscription(ev, id)
    }
    pub fn on(self: &Rc<Self>, ev: Ev, f: impl Fn(&Payload) + 'static) -> Subscription {
        self.listen(ev, false, Rc::new(f))
    }
    pub fn once(self: &Rc<Self>, ev: Ev, f: impl Fn(&Payload) + 'static) -> Subscription {
        self.listen(ev, true, Rc::new(f))
    }
    fn listen(self: &Rc<Self>, ev: Ev, once: bool, f: ListenerFn) -> Subscription {
        let id = self.insert(ev, once, false, f);
        if let Some(r) = &self.r {
            match ev {
                Ev::Data => {
                    r.f.set(DATA_LISTENING);
                    // `resume()` leaves the stream to a 'readable' listener, if there is one.
                    if self.listener_count(Ev::Readable) > 0 {
                        r.f.set(READABLE_LISTENING);
                    }
                    if !r.f.is(HAS_FLOWING | FLOWING, HAS_FLOWING) {
                        self.resume();
                    }
                }
                Ev::Readable if !r.f.has(END_EMITTED | READABLE_LISTENING) => {
                    r.f.set(READABLE_LISTENING | NEED_READABLE | HAS_FLOWING);
                    r.f.clear(FLOWING | EMITTED_READABLE);
                    if r.length.get() > 0 {
                        self.emit_readable();
                    } else {
                        if r.f.has(EOF_READABLE_PENDING) {
                            r.f.clear(EOF_READABLE_PENDING);
                            self.emit_readable();
                        }
                        if !r.f.has(READING) {
                            let c = self.clone();
                            next_tick(move || {
                                c.read(Some(0));
                            });
                        }
                    }
                }
                _ => {}
            }
        }
        self.subscription(ev, id)
    }
    fn off(self: &Rc<Self>, ev: Ev, id: u64) {
        let gone = {
            let mut l = self.listeners[ev as usize].borrow_mut();
            l.iter().position(|x| x.id == id).map(|at| l.remove(at))
        };
        if gone.is_some() || self.any(CLOSE_EMITTED) {
            self.after_off(ev);
        }
    }
    fn after_off(self: &Rc<Self>, ev: Ev) {
        let Some(r) = &self.r else { return };
        if ev == Ev::Readable {
            let c = self.clone();
            next_tick(move || c.update_readable_listening());
        } else if ev == Ev::Data && self.listener_count(Ev::Data) == 0 {
            r.f.clear(DATA_LISTENING);
        }
    }
    /// `removeAllListeners(ev)`.
    pub fn remove_all(self: &Rc<Self>, ev: Ev) {
        let gone = std::mem::take(&mut *self.listeners[ev as usize].borrow_mut());
        if ev == Ev::Readable {
            self.after_off(ev);
        }
        drop(gone);
    }
    /// A listener that panics breaks the stream: once the others are told it is destroyed, or whoever waits for its end would wait for ever.
    pub fn emit(self: &Rc<Self>, ev: Ev, payload: &Payload) -> bool {
        let now = self.listeners[ev as usize].borrow().clone();
        let mut panicked = None;
        for l in &now {
            if l.once {
                self.off(ev, l.id);
            }
            if let Err(panic) = catch_unwind(AssertUnwindSafe(|| (l.f)(payload))) {
                panicked.get_or_insert(panic);
            }
        }
        if let Some(panic) = panicked {
            self.destroy(None);
            resume_unwind(panic);
        }
        if let (true, Ev::Error, Payload::Error(e)) = (now.is_empty(), ev, payload) {
            uncaught(e);
        }
        !now.is_empty()
    }
    pub fn emit0(self: &Rc<Self>, ev: Ev) -> bool {
        self.emit(ev, &Payload::None)
    }

    // --- construct / destroy ---------------------------------------------------------------------
    fn construct(self: &Rc<Self>) {
        self.clear_both(CONSTRUCTED);
        let c = self.clone();
        self.once(Ev::Constructed, move |_| {
            // Node's `[kOnConstructed]` of each side.
            if let Some(r) = &c.r
                && r.f.has(NEED_READABLE)
            {
                c.maybe_read_more();
            }
            if let Some(w) = &c.w {
                if !w.f.has(WRITING) {
                    c.clear_buffer();
                }
                if w.f.has(ENDING) {
                    c.finish_maybe(false);
                }
            }
        });
        let c = self.clone();
        next_tick(move || {
            let Some(construct) = c.methods.borrow().construct.clone() else { return };
            let c2 = c.clone();
            construct(&c, Box::new(move |err| next_tick(move || c2.on_construct(err))));
        });
    }
    fn on_construct(self: &Rc<Self>, err: Option<Error>) {
        self.set_both(CONSTRUCTED);
        if self.main_has(DESTROYED) {
            match &err {
                Some(e) => self.emit(Ev::DestroyReady, &Payload::Error(e)),
                None => self.emit0(Ev::DestroyReady),
            };
        } else if let Some(e) = err {
            self.error_or_destroy(e, true);
        } else {
            self.emit0(Ev::Constructed);
        }
    }
    fn check_error(&self, err: Option<&Error>) {
        let Some(e) = err else { return };
        if let Some(w) = &self.w
            && w.errored.borrow().is_none()
        {
            *w.errored.borrow_mut() = Some(e.clone());
            w.f.set(ERRORED);
        }
        if let Some(r) = &self.r
            && r.errored.borrow().is_none()
        {
            *r.errored.borrow_mut() = Some(e.clone());
            r.f.set(ERRORED);
        }
    }
    pub fn destroy(self: &Rc<Self>, err: Option<Error>) {
        if let Some(m) = &self.legacy {
            return m.destroy(err);
        }
        if self.any(DESTROYED) {
            return;
        }
        // The callbacks of what is still pending run before 'error'.
        if let Some(w) = &self.w
            && (w.f.has(BUFFER_PROCESSING) || !w.buffered.borrow().is_empty() || !w.on_finished.borrow().is_empty())
        {
            let c = self.clone();
            next_tick(move || c.error_buffer());
        }
        self.check_error(err.as_ref());
        self.set_both(DESTROYED);
        if !self.main_has(CONSTRUCTED) {
            let c = self.clone();
            self.once(Ev::DestroyReady, move |p| {
                let er = if let Payload::Error(e) = p { Some((*e).clone()) } else { None };
                c.destroy_now(aggregate(er, err.clone()));
            });
        } else {
            self.destroy_now(err);
        }
    }
    fn destroy_now(self: &Rc<Self>, err: Option<Error>) {
        let c = self.clone();
        let on_destroy: Cb = Box::new(move |err| {
            c.check_error(err.as_ref());
            c.set_both(CLOSED);
            next_tick(move || {
                // 'close' comes whatever a listener of 'error' did.
                let told = catch_unwind(AssertUnwindSafe(|| err.iter().for_each(|e| c.emit_error(e))));
                if c.any(HANDLE_CLOSE) {
                    tokio::task::spawn_local(async move {
                        after_microtasks(12).await;
                        c.emit_close();
                    });
                } else {
                    c.emit_close();
                }
                if let Err(panic) = told {
                    resume_unwind(panic);
                }
            });
        });
        let destroy = self.methods.borrow().destroy.clone();
        match destroy {
            Some(f) => f(self, err, on_destroy),
            None => on_destroy(err),
        }
    }
    fn emit_close(self: &Rc<Self>) {
        self.set_both(CLOSE_EMITTED);
        if self.any(EMIT_CLOSE) {
            self.emit0(Ev::Close);
        }
        self.let_go();
    }
    /// After 'close'.
    pub fn let_go(self: &Rc<Self>) {
        // Once this tick's queue is through only 'pause', 'resume' and 'pipe' can still come, so let go of the other
        // closures: they often own the stream.
        let c = self.clone();
        tokio::task::spawn_local(async move {
            let methods = std::mem::take(&mut *c.methods.borrow_mut());
            let kept = [Ev::Pause as usize, Ev::Resume as usize, Ev::Pipe as usize];
            let gone = c.listeners.iter().enumerate().filter(|(i, _)| !kept.contains(i));
            let listeners: Vec<_> = gone.map(|(_, l)| std::mem::take(&mut *l.borrow_mut())).collect();
            drop((methods, listeners));
        });
    }
    fn emit_error(self: &Rc<Self>, err: &Error) {
        if self.any(ERROR_EMITTED) {
            return;
        }
        self.set_both(ERROR_EMITTED);
        self.emit(Ev::Error, &Payload::Error(err));
    }
    pub fn error_or_destroy(self: &Rc<Self>, err: Error, sync: bool) {
        if self.any(DESTROYED) {
            return;
        }
        if self.any(AUTO_DESTROY) {
            self.destroy(Some(err));
            return;
        }
        self.check_error(Some(&err));
        if sync {
            let c = self.clone();
            next_tick(move || c.emit_error(&err));
        } else {
            self.emit_error(&err);
        }
    }

    // --- readable --------------------------------------------------------------------------------
    /// `push(chunk)`; `None` is `push(null)`.
    pub fn push(self: &Rc<Self>, chunk: Option<Bytes>) -> bool {
        let Some(r) = &self.r else { return false };
        let Some(chunk) = chunk else {
            r.f.clear(READING);
            self.on_eof_chunk();
            return false;
        };
        let objects = r.f.has(OBJECT_MODE);
        if !objects && chunk.is_empty() {
            r.f.clear(READING);
            self.maybe_read_more();
            return self.can_push_more();
        }
        if r.f.has(ENDED) {
            self.error_or_destroy(push_after_eof(), false);
            return false;
        }
        if r.f.has(DESTROYED | ERRORED) {
            return false;
        }
        r.f.clear(READING);
        let text = r.decoder.borrow_mut().as_mut().map(|d| Bytes::from(d.write(&chunk)));
        let chunk = match text {
            Some(t) if t.is_empty() && !objects => {
                self.maybe_read_more();
                return self.can_push_more();
            }
            Some(t) => t,
            None => chunk,
        };
        self.add_chunk(chunk, false);
        self.can_push_more()
    }
    pub fn unshift(self: &Rc<Self>, chunk: Option<Bytes>) -> bool {
        let Some(r) = &self.r else { return false };
        let Some(chunk) = chunk else {
            r.f.clear(READING);
            self.on_eof_chunk();
            return false;
        };
        if chunk.is_empty() && !r.f.has(OBJECT_MODE) {
            return self.can_push_more();
        }
        if r.f.has(END_EMITTED) {
            self.error_or_destroy(unshift_after_end(), false);
        } else if r.f.has(DESTROYED | ERRORED) {
            return false;
        } else {
            self.add_chunk(chunk, true);
        }
        self.can_push_more()
    }
    fn can_push_more(&self) -> bool {
        self.r.as_ref().is_some_and(|r| !r.f.has(ENDED) && (r.length.get() < r.hwm.get() || r.length.get() == 0))
    }
    fn add_chunk(self: &Rc<Self>, chunk: Bytes, front: bool) {
        let Some(r) = &self.r else { return };
        if r.f.is(FLOWING | SYNC | DATA_LISTENING, FLOWING | DATA_LISTENING) && r.length.get() == 0 {
            r.await_drain.borrow_mut().clear();
            r.f.set(DATA_EMITTED);
            self.emit(Ev::Data, &Payload::Data(&chunk));
        } else {
            add(&r.length, if r.f.has(OBJECT_MODE) { 1 } else { chunk.len() });
            if front {
                r.buffer.borrow_mut().push_front(chunk);
            } else {
                r.buffer.borrow_mut().push_back(chunk);
            }
            if r.f.has(NEED_READABLE) {
                self.emit_readable();
            }
        }
        self.maybe_read_more();
    }
    pub fn is_paused(&self) -> bool {
        self.r.as_ref().is_some_and(|r| r.f.has(PAUSED) || r.f.is(HAS_FLOWING | FLOWING, HAS_FLOWING))
    }
    /// `readableFlowing`: `None` until something decides.
    pub fn flowing(&self) -> Option<bool> {
        self.r.as_ref().and_then(|r| r.f.has(HAS_FLOWING).then(|| r.f.has(FLOWING)))
    }
    pub fn set_encoding(&self) {
        let Some(r) = &self.r else { return };
        let mut decoder = StringDecoder::new();
        let mut text = String::new();
        for chunk in r.buffer.borrow().iter() {
            text.push_str(&decoder.write(chunk));
        }
        if r.f.has(ENDED) {
            text.push_str(&decoder.end());
        }
        *r.decoder.borrow_mut() = Some(decoder);
        r.length.set(text.len());
        let mut buffer = r.buffer.borrow_mut();
        buffer.clear();
        if !text.is_empty() {
            buffer.push_back(text.into());
        }
    }
    /// `None` is `NaN`: everything, or the first chunk while flowing.
    fn how_much_to_read(r: &RState, n: Option<usize>) -> usize {
        let length = r.length.get();
        if n == Some(0) || (length == 0 && r.f.has(ENDED)) {
            return 0;
        }
        if r.f.has(OBJECT_MODE) {
            return 1;
        }
        match n {
            None if r.f.has(FLOWING) && length > 0 => r.buffer.borrow().front().map_or(0, Bytes::len),
            None => length,
            Some(n) if n <= length => n,
            Some(_) if r.f.has(ENDED) => length,
            Some(_) => 0,
        }
    }
    fn from_list(r: &RState, n: usize) -> Option<Bytes> {
        let mut buffer = r.buffer.borrow_mut();
        if r.length.get() == 0 {
            return None;
        }
        if r.f.has(OBJECT_MODE) {
            return buffer.pop_front();
        }
        if n >= r.length.get() {
            if buffer.len() == 1 {
                return buffer.pop_front();
            }
            let mut all = Vec::with_capacity(r.length.get());
            buffer.drain(..).for_each(|c| all.extend_from_slice(&c));
            return Some(all.into());
        }
        let front = buffer.front_mut()?;
        if n < front.len() {
            return Some(front.split_to(n));
        }
        if n == front.len() {
            return buffer.pop_front();
        }
        let mut out = Vec::with_capacity(n);
        while out.len() < n {
            let front = buffer.front_mut()?;
            let take = (n - out.len()).min(front.len());
            out.extend_from_slice(&front.split_to(take));
            if front.is_empty() {
                buffer.pop_front();
            }
        }
        Some(out.into())
    }
    pub fn read(self: &Rc<Self>, wanted: Option<usize>) -> Option<Bytes> {
        let r = self.r.as_ref()?;
        if let Some(n) = wanted
            && n > r.hwm.get()
        {
            r.hwm.set(n.next_power_of_two());
        }
        if wanted != Some(0) {
            r.f.clear(EMITTED_READABLE | EOF_READABLE_PENDING);
        }
        let length = r.length.get();
        let full = if r.hwm.get() != 0 { length >= r.hwm.get() } else { length > 0 };
        if wanted == Some(0) && r.f.has(NEED_READABLE) && (full || r.f.has(ENDED)) {
            if length == 0 && r.f.has(ENDED) {
                self.end_readable();
            } else {
                self.emit_readable();
            }
            return None;
        }
        let mut n = Self::how_much_to_read(r, wanted);
        if n == 0 && r.f.has(ENDED) {
            if r.length.get() == 0 {
                self.end_readable();
            }
            return None;
        }
        let mut do_read = r.f.has(NEED_READABLE);
        if r.length.get() == 0 || r.length.get().saturating_sub(n) < r.hwm.get() {
            do_read = true;
        }
        if do_read && r.f.is(READING | ENDED | DESTROYED | ERRORED | CONSTRUCTED, CONSTRUCTED) {
            r.f.set(READING | SYNC);
            if r.length.get() == 0 {
                r.f.set(NEED_READABLE);
            }
            let read = self.methods.borrow().read.clone();
            match read {
                Some(f) => f(self, r.hwm.get()),
                None => self.error_or_destroy(not_implemented("_read()"), false),
            }
            r.f.clear(SYNC);
            if !r.f.has(READING) {
                n = Self::how_much_to_read(r, wanted);
            }
        }
        let ret = if n > 0 { Self::from_list(r, n) } else { None };
        if ret.is_none() {
            if r.length.get() <= r.hwm.get() {
                r.f.set(NEED_READABLE);
            }
            n = 0;
        } else {
            sub(&r.length, n);
            r.await_drain.borrow_mut().clear();
        }
        if r.length.get() == 0 {
            if !r.f.has(ENDED) {
                r.f.set(NEED_READABLE);
            }
            if wanted != Some(n) && r.f.has(ENDED) {
                self.end_readable();
            }
        }
        if let Some(chunk) = &ret
            && !r.f.has(ERROR_EMITTED | CLOSE_EMITTED)
        {
            r.f.set(DATA_EMITTED);
            self.emit(Ev::Data, &Payload::Data(chunk));
        }
        ret
    }
    fn on_eof_chunk(self: &Rc<Self>) {
        let Some(r) = &self.r else { return };
        if r.f.has(ENDED) {
            return;
        }
        let rest = r.decoder.borrow_mut().as_mut().map(StringDecoder::end).filter(|t| !t.is_empty());
        if let Some(text) = rest {
            add(&r.length, if r.f.has(OBJECT_MODE) { 1 } else { text.len() });
            r.buffer.borrow_mut().push_back(text.into());
        }
        r.f.set(ENDED);
        if r.f.has(SYNC) {
            // Inside `_read()`: wait for the tick.
            if r.f.has(FLOWING | NEED_READABLE) || self.listener_count(Ev::Readable) > 0 {
                self.emit_readable();
            } else {
                r.f.set(EOF_READABLE_PENDING);
            }
        } else {
            r.f.clear(NEED_READABLE);
            r.f.set(EMITTED_READABLE);
            self.emit_readable_now();
        }
    }
    fn emit_readable(self: &Rc<Self>) {
        let Some(r) = &self.r else { return };
        r.f.clear(NEED_READABLE);
        if !r.f.has(EMITTED_READABLE) {
            r.f.set(EMITTED_READABLE);
            let c = self.clone();
            next_tick(move || c.emit_readable_now());
        }
    }
    fn emit_readable_now(self: &Rc<Self>) {
        let Some(r) = &self.r else { return };
        if !r.f.has(DESTROYED | ERRORED) && (r.length.get() > 0 || r.f.has(ENDED)) {
            self.emit0(Ev::Readable);
            r.f.clear(EMITTED_READABLE);
        }
        if !r.f.has(FLOWING | ENDED) && r.length.get() <= r.hwm.get() {
            r.f.set(NEED_READABLE);
        }
        self.flow();
    }
    fn maybe_read_more(self: &Rc<Self>) {
        let Some(r) = &self.r else { return };
        if r.f.is(READING_MORE | READING | CONSTRUCTED, CONSTRUCTED) {
            r.f.set(READING_MORE);
            let c = self.clone();
            next_tick(move || {
                let Some(r) = &c.r else { return };
                while !r.f.has(READING | ENDED) && (r.length.get() < r.hwm.get() || (r.f.has(FLOWING) && r.length.get() == 0)) {
                    let before = r.length.get();
                    c.read(Some(0));
                    if before == r.length.get() {
                        break;
                    }
                }
                r.f.clear(READING_MORE);
            });
        }
    }
    fn update_readable_listening(self: &Rc<Self>) {
        let Some(r) = &self.r else { return };
        if self.listener_count(Ev::Readable) > 0 {
            r.f.set(READABLE_LISTENING);
        } else {
            r.f.clear(READABLE_LISTENING);
        }
        if r.f.is(HAS_PAUSED | PAUSED | RESUME_SCHEDULED, HAS_PAUSED | RESUME_SCHEDULED) {
            r.f.set(HAS_FLOWING | FLOWING);
        } else if r.f.has(DATA_LISTENING) {
            self.resume();
        } else if !r.f.has(READABLE_LISTENING) {
            r.f.clear(HAS_FLOWING | FLOWING);
        }
    }
    pub fn resume(self: &Rc<Self>) {
        let Some(r) = &self.r else { return };
        if !r.f.has(FLOWING) {
            r.f.set(HAS_FLOWING);
            if !r.f.has(READABLE_LISTENING) {
                r.f.set(FLOWING);
            }
            if !r.f.has(RESUME_SCHEDULED) {
                r.f.set(RESUME_SCHEDULED);
                let c = self.clone();
                next_tick(move || c.resume_now());
            }
        }
        r.f.set(HAS_PAUSED);
        r.f.clear(PAUSED);
    }
    fn resume_now(self: &Rc<Self>) {
        let Some(r) = &self.r else { return };
        if !r.f.has(READING) {
            self.read(Some(0));
        }
        r.f.clear(RESUME_SCHEDULED);
        self.emit0(Ev::Resume);
        self.flow();
        if r.f.is(FLOWING | READING, FLOWING) {
            self.read(Some(0));
        }
    }
    pub fn pause(self: &Rc<Self>) {
        let Some(r) = &self.r else { return };
        if !r.f.is(HAS_FLOWING | FLOWING, HAS_FLOWING) {
            r.f.set(HAS_FLOWING);
            r.f.clear(FLOWING);
            self.emit0(Ev::Pause);
        }
        r.f.set(HAS_PAUSED | PAUSED);
    }
    fn flow(self: &Rc<Self>) {
        let Some(r) = &self.r else { return };
        while r.f.has(FLOWING) && self.read(None).is_some() {}
    }
    fn end_readable(self: &Rc<Self>) {
        let Some(r) = &self.r else { return };
        if !r.f.has(END_EMITTED | END_SCHEDULED) {
            r.f.set(ENDED | END_SCHEDULED);
            let c = self.clone();
            next_tick(move || c.end_readable_now());
        }
    }
    fn end_readable_now(self: &Rc<Self>) {
        let Some(r) = &self.r else { return };
        r.f.clear(END_SCHEDULED);
        if r.f.has(ERRORED | CLOSE_EMITTED | END_EMITTED) || r.length.get() > 0 {
            return;
        }
        r.f.set(END_EMITTED);
        self.emit0(Ev::End);
        if self.writable() == Some(true) && !self.allow_half_open.get() {
            let c = self.clone();
            next_tick(move || {
                if c.writable() == Some(true) && !c.destroyed() {
                    c.end(None, None);
                }
            });
        } else if r.f.has(AUTO_DESTROY)
            && self.w.as_ref().is_none_or(|w| w.f.has(AUTO_DESTROY) && w.f.has(FINISHED | SIDE_OFF))
        {
            self.destroy(None);
        }
    }

    // --- pipe ------------------------------------------------------------------------------------
    pub fn pipe(self: &Rc<Self>, dest: &Rc<Core>, end: bool) {
        let Some(r) = &self.r else {
            self.error_or_destroy(Error::node("Error", "ERR_STREAM_CANNOT_PIPE", "Cannot pipe, not readable"), false);
            return;
        };
        if r.pipes.borrow().len() == 1 {
            r.f.set(MULTI_AWAIT_DRAIN);
        }
        r.pipes.borrow_mut().push(dest.clone());

        let pipe = Rc::new(Pipe {
            src: self.clone(),
            dest: dest.clone(),
            cleaned_up: Cell::new(false),
            on_drain: RefCell::new(None),
            on_error: RefCell::new(None),
            on_close: RefCell::new(None),
            on_finish: RefCell::new(None),
            others: RefCell::new(Vec::new()),
        });
        let mut others = Vec::new();
        let end_fn: Rc<dyn Fn()> = if end {
            let d = dest.clone();
            Rc::new(move || d.end(None, None))
        } else {
            let p = pipe.clone();
            Rc::new(move || p.unpipe())
        };
        if r.f.has(END_EMITTED) {
            next_tick(move || end_fn());
        } else {
            others.push(self.once(Ev::End, move |_| end_fn()));
        }
        let p = pipe.clone();
        others.push(dest.on(Ev::Unpipe, move |payload| {
            if let Payload::Pipe(src, taken) = payload
                && Rc::ptr_eq(src, &p.src)
                && !taken.replace(true)
            {
                p.cleanup();
            }
        }));
        let p = pipe.clone();
        others.push(self.on(Ev::Data, move |payload| {
            if let Payload::Data(chunk) = payload
                && !p.dest.write((*chunk).clone(), None)
            {
                p.pause();
            }
        }));
        *pipe.others.borrow_mut() = others;
        let p = pipe.clone();
        *pipe.on_error.borrow_mut() = Some(dest.prepend(Ev::Error, move |payload| {
            let Payload::Error(e) = payload else { return };
            p.unpipe();
            if let Some(s) = &*p.on_error.borrow() {
                s.off();
            }
            if p.dest.listener_count(Ev::Error) == 0 {
                if p.dest.legacy.is_some() || p.dest.main_has(ERROR_EMITTED) {
                    p.dest.emit(Ev::Error, payload);
                } else {
                    p.dest.error_or_destroy((*e).clone(), false);
                }
            }
        }));
        let p = pipe.clone();
        *pipe.on_close.borrow_mut() = Some(dest.once(Ev::Close, move |_| {
            if let Some(s) = &*p.on_finish.borrow() {
                s.off();
            }
            p.unpipe();
        }));
        let p = pipe.clone();
        *pipe.on_finish.borrow_mut() = Some(dest.once(Ev::Finish, move |_| {
            if let Some(s) = &*p.on_close.borrow() {
                s.off();
            }
            p.unpipe();
        }));
        dest.emit(Ev::Pipe, &Payload::Pipe(self, &Cell::new(false)));
        if dest.need_drain() {
            pipe.pause();
        } else if !r.f.has(FLOWING) {
            self.resume();
        }
    }
    /// `unpipe(dest)`.
    pub fn unpipe(self: &Rc<Self>, dest: &Rc<Core>) {
        let Some(r) = &self.r else { return };
        let at = r.pipes.borrow().iter().position(|d| Rc::ptr_eq(d, dest));
        let Some(at) = at else { return };
        r.pipes.borrow_mut().remove(at);
        if r.pipes.borrow().is_empty() {
            self.pause();
        }
        dest.emit(Ev::Unpipe, &Payload::Pipe(self, &Cell::new(false)));
    }

    // --- writable --------------------------------------------------------------------------------
    /// `writableNeedDrain`.
    pub fn need_drain(&self) -> bool {
        if let Some(m) = &self.legacy {
            return m.writable_need_drain();
        }
        self.w.as_ref().is_some_and(|w| !w.f.has(DESTROYED | ENDING) && w.f.has(NEED_DRAIN))
    }
    pub fn write(self: &Rc<Self>, chunk: Bytes, cb: Option<Cb>) -> bool {
        if let Some(m) = &self.legacy {
            return m.write(chunk, cb.map(Callback));
        }
        self.try_write(chunk, cb).unwrap_or(false)
    }
    /// Err: the write was refused (after `end()`, or destroyed).
    fn try_write(self: &Rc<Self>, chunk: Bytes, cb: Option<Cb>) -> Result<bool, Error> {
        let refused = match &self.w {
            None => Some(not_implemented("_write()")),
            Some(w) if w.f.has(ENDING) => Some(write_after_end()),
            Some(w) if w.f.has(DESTROYED) => Some(destroyed("write")),
            _ => None,
        };
        let (Some(w), None) = (&self.w, &refused) else {
            let err = refused.unwrap_or_else(write_after_end);
            let e = err.clone();
            next_tick(move || {
                if let Some(cb) = cb {
                    cb(Some(e));
                }
            });
            self.error_or_destroy(err.clone(), true);
            return Err(err);
        };
        w.pendingcb.set(w.pendingcb.get() + 1);
        let len = if w.f.has(OBJECT_MODE) { 1 } else { chunk.len() };
        add(&w.length, len);
        if !w.f.is(WRITING | ERRORED | CORKED | CONSTRUCTED, CONSTRUCTED) {
            w.buffered.borrow_mut().push_back((chunk, cb));
        } else {
            self.do_write(w, len, vec![chunk], false, cb);
        }
        let ret = w.length.get() < w.hwm.get() || w.length.get() == 0;
        if !ret {
            w.f.set(NEED_DRAIN);
        }
        Ok(ret && !w.f.has(DESTROYED | ERRORED))
    }
    /// `writableCorked`.
    pub fn corked(&self) -> u32 {
        self.w.as_ref().map_or(0, |w| w.corked.get())
    }
    /// `_writableState.corked = 1; uncork()`.
    pub fn uncork_all(self: &Rc<Self>) {
        if let Some(w) = &self.w {
            w.corked.set(1);
        }
        self.uncork();
    }
    pub fn cork(&self) {
        if let Some(m) = &self.legacy {
            return m.cork();
        }
        if let Some(w) = &self.w {
            w.f.set(CORKED);
            w.corked.set(w.corked.get() + 1);
        }
    }
    pub fn uncork(self: &Rc<Self>) {
        if let Some(m) = &self.legacy {
            return m.uncork();
        }
        let Some(w) = &self.w else { return };
        if w.corked.get() > 0 {
            w.corked.set(w.corked.get() - 1);
            if w.corked.get() == 0 {
                w.f.clear(CORKED);
            }
            if !w.f.has(WRITING) {
                self.clear_buffer();
            }
        }
    }
    fn do_write(self: &Rc<Self>, w: &WState, len: usize, mut chunks: Vec<Bytes>, writev: bool, cb: Option<Cb>) {
        w.writelen.set(len);
        *w.write_cb.borrow_mut() = cb;
        w.f.set(WRITING | SYNC | EXPECT_WRITE_CB);
        let c = self.clone();
        let on_write: Cb = Box::new(move |er| c.on_write(er));
        if w.f.has(DESTROYED) {
            on_write(Some(destroyed("write")));
        } else {
            let (write, write_many) = {
                let m = self.methods.borrow();
                (m.write.clone(), m.writev.clone())
            };
            match (write, write_many) {
                (_, Some(f)) if writev => f(self, chunks, on_write),
                (Some(f), _) => f(self, chunks.pop().unwrap_or_default(), on_write),
                (None, Some(f)) => f(self, chunks, on_write),
                (None, None) => on_write(Some(not_implemented("_write()"))),
            }
        }
        w.f.clear(SYNC);
    }
    fn on_write(self: &Rc<Self>, er: Option<Error>) {
        let Some(w) = &self.w else { return };
        let sync = w.f.has(SYNC);
        let cb = w.write_cb.borrow_mut().take();
        w.f.clear(WRITING | EXPECT_WRITE_CB);
        sub(&w.length, w.writelen.replace(0));
        if let Some(er) = er {
            self.check_error(Some(&er));
            let c = self.clone();
            let fail = move || {
                if let Some(w) = &c.w {
                    w.pendingcb.set(w.pendingcb.get() - 1);
                }
                if let Some(cb) = cb {
                    cb(Some(er.clone()));
                }
                c.error_buffer();
                c.error_or_destroy(er, false);
            };
            if sync {
                next_tick(fail);
            } else {
                fail();
            }
            return;
        }
        if !w.buffered.borrow().is_empty() {
            self.clear_buffer();
        }
        if !sync {
            self.after_write(cb);
            return;
        }
        let need_drain = w.f.has(NEED_DRAIN) && w.length.get() == 0;
        if cb.is_some() {
            w.f.set(AFTER_WRITE_PENDING);
            let c = self.clone();
            next_tick(move || c.after_write(cb));
        } else if !w.f.has(AFTER_WRITE_PENDING) && (need_drain || w.f.has(OBJECT_MODE)) {
            w.f.set(AFTER_WRITE_PENDING);
            let c = self.clone();
            next_tick(move || c.after_write(None));
        } else {
            w.pendingcb.set(w.pendingcb.get() - 1);
            if w.f.has(ENDING) {
                self.finish_maybe(true);
            }
        }
    }
    fn after_write(self: &Rc<Self>, cb: Option<Cb>) {
        let Some(w) = &self.w else { return };
        w.f.clear(AFTER_WRITE_PENDING);
        if w.f.is(ENDING | NEED_DRAIN | DESTROYED, NEED_DRAIN) && w.length.get() == 0 {
            w.f.clear(NEED_DRAIN);
            self.emit0(Ev::Drain);
        }
        w.pendingcb.set(w.pendingcb.get() - 1);
        if let Some(cb) = cb {
            cb(None);
        }
        if w.f.has(DESTROYED) {
            self.error_buffer();
        }
        if w.f.has(ENDING) {
            self.finish_maybe(true);
        }
    }
    /// Fails everything still buffered.
    fn error_buffer(self: &Rc<Self>) {
        let Some(w) = &self.w else { return };
        if w.f.has(WRITING) {
            return;
        }
        let errored = w.errored.borrow().clone();
        loop {
            let next = w.buffered.borrow_mut().pop_front();
            let Some((chunk, cb)) = next else { break };
            sub(&w.length, if w.f.has(OBJECT_MODE) { 1 } else { chunk.len() });
            if let Some(cb) = cb {
                cb(Some(errored.clone().unwrap_or_else(|| destroyed("write"))));
            }
        }
        self.call_finished(Some(errored.unwrap_or_else(|| destroyed("end"))));
    }
    /// Writes what is buffered, until a write does not finish at once.
    fn clear_buffer(self: &Rc<Self>) {
        let Some(w) = &self.w else { return };
        if !w.f.is(DESTROYED | BUFFER_PROCESSING | CORKED | CONSTRUCTED, CONSTRUCTED) || w.buffered.borrow().is_empty() {
            return;
        }
        w.f.set(BUFFER_PROCESSING);
        let many = w.buffered.borrow().len() > 1 && self.methods.borrow().writev.is_some();
        if many {
            let all = std::mem::take(&mut *w.buffered.borrow_mut());
            w.pendingcb.set(w.pendingcb.get() - (all.len() as i64 - 1));
            let (chunks, cbs): (Vec<_>, Vec<_>) = all.into_iter().unzip();
            let cbs: Vec<Cb> = cbs.into_iter().flatten().collect();
            let cb: Option<Cb> = (!cbs.is_empty()).then(|| Box::new(move |err: Option<Error>| cbs.into_iter().for_each(|cb| cb(err.clone()))) as Cb);
            self.do_write(w, w.length.get(), chunks, true, cb);
        } else {
            loop {
                let next = w.buffered.borrow_mut().pop_front();
                let Some((chunk, cb)) = next else { break };
                let len = if w.f.has(OBJECT_MODE) { 1 } else { chunk.len() };
                self.do_write(w, len, vec![chunk], false, cb);
                if w.f.has(WRITING) {
                    break;
                }
            }
        }
        w.f.clear(BUFFER_PROCESSING);
    }
    pub fn end(self: &Rc<Self>, chunk: Option<Bytes>, cb: Option<Cb>) {
        if let Some(m) = &self.legacy {
            return m.end(chunk, cb.map(Callback));
        }
        let Some(w) = &self.w else { return };
        let mut err = chunk.and_then(|c| self.try_write(c, None).err());
        if w.f.has(CORKED) {
            w.corked.set(1);
            self.uncork();
        }
        if err.is_some() {
        } else if !w.f.has(ENDING | ERRORED) {
            w.f.set(ENDING);
            self.finish_maybe(true);
            w.f.set(ENDED);
        } else if w.f.has(FINISHED) {
            err = Some(already_finished("end"));
        } else if w.f.has(DESTROYED) {
            err = Some(destroyed("end"));
        }
        let Some(cb) = cb else { return };
        if err.is_some() || w.f.has(ERRORED) {
            let err = err.or_else(|| w.errored.borrow().clone());
            next_tick(move || cb(err));
        } else if w.f.has(FINISHED) {
            next_tick(move || cb(None));
        } else {
            w.on_finished.borrow_mut().push(cb);
        }
    }
    fn need_finish(w: &WState) -> bool {
        w.f.is(
            ENDING | DESTROYED | CONSTRUCTED | FINISHED | WRITING | BUFFER_PROCESSING | ERROR_EMITTED | CLOSE_EMITTED | ERRORED,
            ENDING | CONSTRUCTED,
        ) && w.buffered.borrow().is_empty()
            && w.length.get() == 0
    }
    fn on_final(self: &Rc<Self>, err: Option<Error>) {
        let Some(w) = &self.w else { return };
        w.pendingcb.set(w.pendingcb.get() - 1);
        if let Some(err) = err {
            self.call_finished(Some(err.clone()));
            self.error_or_destroy(err, w.f.has(SYNC));
        } else if Self::need_finish(w) {
            w.f.set(PREFINISHED);
            // Some streams assume 'finish' comes no sooner than the next tick.
            w.pendingcb.set(w.pendingcb.get() + 1);
            let c = self.clone();
            next_tick(move || c.finish());
        }
    }
    fn prefinish(self: &Rc<Self>, w: &WState) {
        if w.f.has(PREFINISHED | FINAL_CALLED) {
            return;
        }
        let f = self.methods.borrow().final_.clone().filter(|_| !w.f.has(DESTROYED));
        if let Some(f) = f {
            w.f.set(FINAL_CALLED | SYNC);
            w.pendingcb.set(w.pendingcb.get() + 1);
            let c = self.clone();
            f(self, Box::new(move |err| c.on_final(err)));
            w.f.clear(SYNC);
        } else {
            w.f.set(FINAL_CALLED | PREFINISHED);
        }
    }
    fn finish_maybe(self: &Rc<Self>, sync: bool) {
        let Some(w) = &self.w else { return };
        if !Self::need_finish(w) {
            return;
        }
        self.prefinish(w);
        if w.pendingcb.get() != 0 {
            return;
        }
        if sync {
            w.pendingcb.set(w.pendingcb.get() + 1);
            let c = self.clone();
            next_tick(move || {
                let Some(w) = &c.w else { return };
                if Self::need_finish(w) {
                    c.finish();
                } else {
                    w.pendingcb.set(w.pendingcb.get() - 1);
                }
            });
        } else if Self::need_finish(w) {
            w.pendingcb.set(w.pendingcb.get() + 1);
            self.finish();
        }
    }
    fn finish(self: &Rc<Self>) {
        let Some(w) = &self.w else { return };
        w.pendingcb.set(w.pendingcb.get() - 1);
        w.f.set(FINISHED);
        self.call_finished(None);
        self.emit0(Ev::Finish);
        if w.f.has(AUTO_DESTROY)
            && self.r.as_ref().is_none_or(|r| r.f.has(AUTO_DESTROY) && r.f.has(END_EMITTED | SIDE_OFF))
        {
            self.destroy(None);
        }
    }
    fn call_finished(&self, err: Option<Error>) {
        let Some(w) = &self.w else { return };
        let cbs = std::mem::take(&mut *w.on_finished.borrow_mut());
        cbs.into_iter().for_each(|cb| cb(err.clone()));
    }
}

/// One `src.pipe(dest)`: the listeners it added, and how they go away.
struct Pipe {
    src: Rc<Core>,
    dest: Rc<Core>,
    cleaned_up: Cell<bool>,
    on_drain: RefCell<Option<Subscription>>,
    on_error: RefCell<Option<Subscription>>,
    on_close: RefCell<Option<Subscription>>,
    on_finish: RefCell<Option<Subscription>>,
    others: RefCell<Vec<Subscription>>,
}
impl Pipe {
    fn unpipe(&self) {
        self.src.unpipe(&self.dest);
    }
    fn cleanup(self: &Rc<Self>) {
        let had_drain = self.on_drain.borrow().is_some();
        for s in [&self.on_close, &self.on_finish, &self.on_drain, &self.on_error] {
            let s = s.borrow().clone();
            if let Some(s) = s {
                s.off();
            }
        }
        std::mem::take(&mut *self.others.borrow_mut()).iter().for_each(Subscription::off);
        self.cleaned_up.set(true);
        // A source stopped by this destination has nobody else to start it again.
        let awaited = self.src.r.as_ref().is_some_and(|r| r.f.has(MULTI_AWAIT_DRAIN) || !r.await_drain.borrow().is_empty());
        if had_drain && awaited && self.dest.need_drain_flag() {
            self.drained();
        }
    }
    fn pause(self: &Rc<Self>) {
        if !self.cleaned_up.get()
            && let Some(r) = &self.src.r
        {
            let (count, listed) = {
                let pipes = r.pipes.borrow();
                (pipes.len(), pipes.iter().any(|d| Rc::ptr_eq(d, &self.dest)))
            };
            if count == 1 && listed {
                *r.await_drain.borrow_mut() = vec![self.dest.clone()];
                r.f.clear(MULTI_AWAIT_DRAIN);
            } else if count > 1 && listed {
                let mut waiting = r.await_drain.borrow_mut();
                if !waiting.iter().any(|d| Rc::ptr_eq(d, &self.dest)) {
                    waiting.push(self.dest.clone());
                }
            }
            self.src.pause();
        }
        if self.on_drain.borrow().is_none() {
            let p = self.clone();
            let s = self.dest.on(Ev::Drain, move |_| p.drained());
            *self.on_drain.borrow_mut() = Some(s);
        }
    }
    fn drained(&self) {
        let Some(r) = &self.src.r else { return };
        r.await_drain.borrow_mut().retain(|d| !Rc::ptr_eq(d, &self.dest));
        if r.await_drain.borrow().is_empty() && r.f.has(DATA_LISTENING) {
            self.src.resume();
        }
    }
}
impl Core {
    fn need_drain_flag(&self) -> bool {
        self.legacy.is_some() || self.w.as_ref().is_none_or(|w| w.f.has(NEED_DRAIN))
    }
}
