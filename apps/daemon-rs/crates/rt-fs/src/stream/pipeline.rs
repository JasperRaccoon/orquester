//! `finished` and `pipeline` (`lib/internal/streams/{end-of-stream,pipeline}.js`).
use super::core::*;
use super::errors::*;
use super::AnyStream;
use rt_core::abort::{AbortSignal, node_abort_error};
use rt_core::events::Subscription;
use rt_core::{Deferred, Error, Promise, Result, next_tick};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// The options of `finished`. `readable`/`writable`: false stops waiting for that side.
#[derive(Clone, Default)]
pub struct FinishedOptions {
    pub readable: Option<bool>,
    pub writable: Option<bool>,
    pub signal: Option<AbortSignal>,
    /// `cleanup: true`: take the listeners off once settled.
    pub cleanup: bool,
    /// `error: false`: an `error` event does not settle it.
    pub ignore_error: bool,
}
/// The options of `pipeline`.
#[derive(Clone, Default)]
pub struct PipelineOptions {
    /// An abort destroys every stream and rejects with an `AbortError`.
    pub signal: Option<AbortSignal>,
    /// `end: false`: leave the last stream open.
    pub no_end: bool,
}

/// `finished(stream)`: resolves when it ended, finished or closed; rejects when it broke or closed early.
pub fn finished(stream: &dyn AnyStream) -> Promise<Result<()>> {
    finished_with(stream, FinishedOptions::default())
}
/// `finished(stream, options)`.
pub fn finished_with(stream: &dyn AnyStream, options: FinishedOptions) -> Promise<Result<()>> {
    let d = Deferred::new();
    let done = d.clone();
    finished_cb(stream, options, move |r| {
        done.resolve(r);
    });
    d.promise()
}
/// `finished(stream, options, callback)`: called within the event that ends it. `off()` is the cleanup it returns.
pub fn finished_cb(stream: &dyn AnyStream, options: FinishedOptions, f: impl FnOnce(Result<()>) + 'static) -> Subscription {
    type Cleanup = Rc<dyn Fn()>;
    let (called, cleanup): (Rc<Cell<bool>>, Rc<RefCell<Option<Cleanup>>>) = Default::default();
    let (over, on_done) = (called.clone(), cleanup.clone());
    let clean = eos(
        &stream.stream().0,
        &options,
        Box::new(move |err| {
            over.set(true);
            let clean = on_done.borrow_mut().take();
            if let Some(clean) = clean {
                clean();
            }
            f(err.map_or(Ok(()), Err));
        }),
    );
    if options.cleanup && !called.get() {
        *cleanup.borrow_mut() = Some(clean.clone());
    }
    Subscription::new(move || clean())
}

impl Core {
    fn is_readable_stream(&self) -> bool {
        // A legacy message has `pipe` too, and nothing that says it is not readable.
        self.legacy.is_some() || self.r.as_ref().is_some_and(|r| !r.f.has(SIDE_OFF))
    }
    fn is_writable_stream(&self) -> bool {
        self.legacy.is_some() || self.w.as_ref().is_some_and(|w| !w.f.has(SIDE_OFF))
    }
    /// `isReadableFinished(stream, false)`.
    fn is_readable_finished(&self, strict: bool) -> bool {
        self.is_readable_stream()
            && self.r.as_ref().is_some_and(|r| {
                !r.f.has(ERRORED) && (r.f.has(END_EMITTED) || (!strict && r.f.has(ENDED) && r.length.get() == 0))
            })
    }
    /// `isWritableFinished(stream, false)`.
    fn is_writable_finished(&self) -> bool {
        if let Some(m) = &self.legacy {
            return m.writable_finished();
        }
        self.is_writable_stream()
            && self
                .w
                .as_ref()
                .is_some_and(|w| w.f.has(FINISHED) || (!w.f.has(ERRORED) && w.f.has(ENDED) && w.length.get() == 0))
    }
    /// `isReadable(stream)`; `None` where the stream has no such side.
    fn is_readable(&self) -> Option<bool> {
        let readable = self.readable()?;
        Some(!self.destroyed() && self.is_readable_stream() && readable && !self.is_readable_finished(true))
    }
    /// `isWritable(stream)`; `None` where the stream has no such side.
    fn is_writable(&self) -> Option<bool> {
        let writable = self.writable()?;
        let ended = self.legacy.as_ref().is_some_and(|m| m.writable_ended());
        Some(!self.destroyed() && self.is_writable_stream() && writable && !ended)
    }
    /// `isFinished(stream)`.
    fn is_finished(&self) -> bool {
        self.destroyed() || (self.is_readable() != Some(true) && self.is_writable() != Some(true))
    }
    /// Node's internal `destroyer`: one that had not finished ends with an `AbortError`.
    pub fn destroyer(self: &Rc<Self>, err: Option<Error>) {
        if self.destroyed() {
            return;
        }
        let err = err.or_else(|| (!self.is_finished()).then(|| node_abort_error(None)));
        if let Some(m) = &self.legacy {
            return m.abort(err);
        }
        let before = self.before_destroyer.borrow().clone();
        if before.is_some_and(|f| f()) {
            return;
        }
        self.destroy(err);
    }
}

fn close_error(s: &Core, readable: bool, readable_finished: bool, writable: bool, writable_finished: bool) -> Option<Error> {
    if let Some(e) = s.errored() {
        return Some(e);
    }
    if readable && !readable_finished && s.legacy.is_none() && s.is_readable_stream() && !s.is_readable_finished(false) {
        return Some(premature_close());
    }
    if writable && !writable_finished && !s.is_writable_finished() {
        return Some(premature_close());
    }
    None
}

/// `finished(stream, options, callback)`; the returned function takes the listeners off.
pub(crate) fn eos(s: &Rc<Core>, options: &FinishedOptions, callback: Cb) -> Rc<dyn Fn()> {
    let readable = options.readable.unwrap_or_else(|| s.is_readable_stream());
    let writable = options.writable.unwrap_or_else(|| s.is_writable_stream());
    let will_emit_close = s.legacy.as_ref().map_or_else(|| s.main_has(AUTO_DESTROY) && s.main_has(EMIT_CLOSE) && !s.main_has(CLOSED), |m| m.will_emit_close())
        && s.is_readable_stream() == readable
        && s.is_writable_stream() == writable;
    let writable_finished = s.is_writable_finished();
    let readable_finished = s.is_readable_finished(false);

    // `Some(result)`: it is already over.
    let immediate = if s.closed() {
        Some(close_error(s, readable, readable_finished, writable, writable_finished))
    } else if s.any(ERROR_EMITTED) {
        (!will_emit_close).then(|| s.errored())
    } else if (!readable
        && (!will_emit_close || s.is_readable() == Some(true))
        && (writable_finished || s.is_writable() == Some(false))
        && s.w.as_ref().is_none_or(|w| w.pendingcb.get() == 0))
        || (!writable
            && (!will_emit_close || s.is_writable() == Some(true))
            && (readable_finished || s.is_readable() == Some(false)))
    {
        Some(s.errored())
    } else {
        None
    };

    let callback = Rc::new(RefCell::new(Some(callback)));
    let subs: Rc<RefCell<Vec<Subscription>>> = Rc::default();
    let cleanup: Rc<dyn Fn()> = {
        let (callback, subs) = (callback.clone(), subs.clone());
        Rc::new(move || {
            let gone = callback.borrow_mut().take();
            std::mem::take(&mut *subs.borrow_mut()).iter().for_each(Subscription::off);
            drop(gone);
        })
    };
    if immediate.is_some() && !options.ignore_error {
        subs.borrow_mut().push(s.on(Ev::Error, |_| {}));
    }
    let immediate = immediate.or_else(|| {
        let signal = options.signal.as_ref().filter(|s| s.aborted())?;
        Some(Some(node_abort_error(signal.reason())))
    });
    if let Some(result) = immediate {
        next_tick(move || {
            let cb = callback.borrow_mut().take();
            if let Some(cb) = cb {
                cb(result);
            }
        });
        return cleanup;
    }

    // Calls back once; the listeners stay, as in Node, until `cleanup`.
    let abort_id: Rc<Cell<Option<u64>>> = Rc::default();
    let settle: Rc<dyn Fn(Option<Error>)> = {
        let (callback, signal, abort_id) = (callback.clone(), options.signal.clone(), abort_id.clone());
        Rc::new(move |err| {
            let cb = callback.borrow_mut().take();
            if let (Some(signal), Some(id)) = (&signal, abort_id.take()) {
                signal.off(id);
            }
            if let Some(cb) = cb {
                cb(err);
            }
        })
    };
    let wait_close = Rc::new(Cell::new(will_emit_close));
    let (r_done, w_done) = (Rc::new(Cell::new(readable_finished)), Rc::new(Cell::new(writable_finished)));
    let mut l = Vec::new();
    let on_finish: Rc<dyn Fn()> = {
        let (c, wait, r_done, w_done, settle) = (s.clone(), wait_close.clone(), r_done.clone(), w_done.clone(), settle.clone());
        Rc::new(move || {
            w_done.set(true);
            // Destroyed already: the close may not come.
            if c.destroyed() {
                wait.set(false);
            }
            if wait.get() && (c.readable() != Some(true) || readable) {
                return;
            }
            if !readable || r_done.get() {
                settle(None);
            }
        })
    };
    if writable && s.w.is_none() && s.legacy.as_ref().is_none_or(|m| m.will_emit_close()) {
        for ev in [Ev::End, Ev::Close] {
            let (c, on_finish) = (s.clone(), on_finish.clone());
            l.push(s.on(ev, move |_| {
                if c.writable() != Some(true) {
                    on_finish();
                }
            }));
        }
    }
    {
        let (c, wait, r_done, w_done, settle) = (s.clone(), wait_close, r_done.clone(), w_done.clone(), settle.clone());
        l.push(s.on(Ev::End, move |_| {
            r_done.set(true);
            if c.destroyed() {
                wait.set(false);
            }
            if wait.get() && (c.writable() != Some(true) || writable) {
                return;
            }
            if !writable || w_done.get() {
                settle(None);
            }
        }));
    }
    l.push(s.on(Ev::Finish, move |_| on_finish()));
    if !options.ignore_error {
        let settle = settle.clone();
        l.push(s.on(Ev::Error, move |p| {
            if let Payload::Error(e) = p {
                settle(Some((*e).clone()));
            }
        }));
    }
    {
        let (c, settle) = (s.clone(), settle.clone());
        l.push(s.on(Ev::Close, move |_| settle(close_error(&c, readable, r_done.get(), writable, w_done.get()))));
    }
    *subs.borrow_mut() = l;
    if let Some(signal) = &options.signal {
        let (cleanup, callback) = (cleanup.clone(), callback);
        abort_id.set(Some(signal.on_abort(move |reason| {
            let cb = callback.borrow_mut().take();
            cleanup();
            if let Some(cb) = cb {
                cb(Some(node_abort_error(Some(reason.clone()))));
            }
        })));
    }
    cleanup
}

/// `pipeline(a, b, c)`: pipes them, and destroys them all when one fails. Resolves when the last one is done.
/// A source that is an async generator goes through `Readable::from_stream`.
pub fn pipeline(streams: &[&dyn AnyStream]) -> Promise<Result<()>> {
    pipeline_with(streams, PipelineOptions::default())
}
/// `pipeline(a, b, c, { signal, end })`.
pub fn pipeline_with(streams: &[&dyn AnyStream], options: PipelineOptions) -> Promise<Result<()>> {
    let d = Deferred::new();
    let done = d.clone();
    let result = start(
        streams,
        &options,
        Box::new(move |err| {
            done.resolve(err.map_or(Ok(()), Err));
        }),
    );
    if let Err(e) = result {
        d.resolve(Err(e));
    }
    d.promise()
}
/// `pipeline(…streams, callback)`; Err is what it throws.
pub(crate) fn start(streams: &[&dyn AnyStream], options: &PipelineOptions, callback: Cb) -> Result<()> {
    let streams: Vec<Rc<Core>> = streams.iter().map(|s| s.stream().0).collect();
    Pipeline::start(&streams, options, callback)
}

type Destroy = Box<dyn FnOnce(Option<Error>)>;
struct Pipeline {
    callback: RefCell<Option<Cb>>,
    error: RefCell<Option<Error>>,
    pending: Cell<i32>,
    destroys: RefCell<Vec<Destroy>>,
    last_cleanup: RefCell<Vec<Box<dyn FnOnce()>>>,
    abort: RefCell<Option<(AbortSignal, u64)>>,
}
impl Pipeline {
    fn start(streams: &[Rc<Core>], options: &PipelineOptions, callback: Cb) -> Result<()> {
        if streams.len() < 2 {
            return Err(missing_streams());
        }
        let p = Rc::new(Self {
            callback: RefCell::new(Some(callback)),
            error: RefCell::default(),
            pending: Cell::new(0),
            destroys: RefCell::default(),
            last_cleanup: RefCell::default(),
            abort: RefCell::default(),
        });
        if let Some(signal) = &options.signal
            && !signal.aborted()
        {
            let this = p.clone();
            let id = signal.on_abort(move |reason| this.finish_with(Some(node_abort_error(Some(reason.clone()))), false));
            *p.abort.borrow_mut() = Some((signal.clone(), id));
        }
        let last = streams.len() - 1;
        for (i, s) in streams.iter().enumerate() {
            let (reading, writing) = (i < last, i > 0);
            let end = reading || !options.no_end;
            if let Some(next) = streams.get(i + 1)
                && (next.closed() || next.destroyed())
            {
                return Err(unable_to_pipe());
            }
            let open_end = i == last && s.is_readable() == Some(true);
            if end {
                let cleanup = p.destroyer(s, reading, writing);
                if open_end {
                    p.last_cleanup.borrow_mut().push(Box::new(move || cleanup()));
                }
            }
            // The error is caught here so that the first one wins over a premature close.
            let this = p.clone();
            let on_error = s.on(Ev::Error, move |payload| {
                if let Payload::Error(e) = payload
                    && e.name() != "AbortError"
                    && e.code() != Some("ERR_STREAM_PREMATURE_CLOSE")
                {
                    this.finish_with(Some((*e).clone()), false);
                }
            });
            if open_end {
                p.last_cleanup.borrow_mut().push(Box::new(move || on_error.off()));
            }
            if i > 0 {
                if streams[i - 1].r.is_none() {
                    return Err(not_a_source(if i == 1 { "Duplexify" } else { "Writable" }));
                }
                p.pending.set(p.pending.get() + 2);
                let cleanup = p.pipe(&streams[i - 1], s, end);
                if open_end {
                    p.last_cleanup.borrow_mut().push(Box::new(move || cleanup()));
                }
            }
        }
        if let Some(signal) = options.signal.clone().filter(AbortSignal::aborted) {
            next_tick(move || p.finish_with(Some(node_abort_error(signal.reason())), false));
        }
        Ok(())
    }
    fn destroyer(self: &Rc<Self>, s: &Rc<Core>, reading: bool, writing: bool) -> Rc<dyn Fn()> {
        let finished = Rc::new(Cell::new(false));
        let f = finished.clone();
        s.on(Ev::Close, move |_| f.set(true));
        let f = finished.clone();
        let options = FinishedOptions { readable: Some(reading), writable: Some(writing), ..Default::default() };
        let cleanup = eos(s, &options, Box::new(move |err| f.set(err.is_none())));
        let s = s.clone();
        self.destroys.borrow_mut().push(Box::new(move |err| {
            if !finished.replace(true) {
                s.destroyer(Some(err.unwrap_or_else(|| destroyed("pipe"))));
            }
        }));
        cleanup
    }
    fn finish(self: &Rc<Self>, err: Option<Error>) {
        self.pending.set(self.pending.get() - 1);
        self.finish_with(err, self.pending.get() == 0);
    }
    fn finish_with(self: &Rc<Self>, err: Option<Error>, last: bool) {
        if let Some(e) = err {
            let mut held = self.error.borrow_mut();
            if held.as_ref().is_none_or(|h| h.code() == Some("ERR_STREAM_PREMATURE_CLOSE") || h.name() == "AbortError") {
                *held = Some(e);
            }
        }
        let error = self.error.borrow().clone();
        if error.is_none() && !last {
            return;
        }
        for destroy in std::mem::take(&mut *self.destroys.borrow_mut()) {
            destroy(error.clone());
        }
        if let Some((signal, id)) = self.abort.borrow_mut().take() {
            signal.off(id);
        }
        if last {
            let cleanups = std::mem::take(&mut *self.last_cleanup.borrow_mut());
            if error.is_none() {
                cleanups.into_iter().for_each(|f| f());
            }
            if let Some(callback) = self.callback.borrow_mut().take() {
                next_tick(move || callback(error));
            }
        }
    }
    fn pipe(self: &Rc<Self>, src: &Rc<Core>, dst: &Rc<Core>, end: bool) -> Rc<dyn Fn()> {
        let ended = Rc::new(Cell::new(false));
        let (this, flag) = (self.clone(), ended.clone());
        dst.on(Ev::Close, move |_| {
            if !flag.get() {
                this.finish_with(Some(premature_close()), false);
            }
        });
        src.pipe(dst, false);
        if end {
            let d = dst.clone();
            let end_fn = move || {
                ended.set(true);
                d.end(None, None);
            };
            if src.is_readable_finished(true) {
                next_tick(end_fn);
            } else {
                src.once(Ev::End, move |_| end_fn());
            }
        } else {
            self.finish(None);
        }
        let (this, s) = (self.clone(), src.clone());
        let only_read = FinishedOptions { readable: Some(true), writable: Some(false), ..Default::default() };
        eos(
            src,
            &only_read,
            Box::new(move |err| {
                let premature = err.as_ref().is_some_and(|e| e.code() == Some("ERR_STREAM_PREMATURE_CLOSE"));
                if premature && s.r.as_ref().is_some_and(|r| r.f.has(ENDED) && !r.f.has(ERRORED | ERROR_EMITTED)) {
                    // Closed with its data still on the way: wait for whichever comes.
                    let (a, b) = (this.clone(), this);
                    s.once(Ev::End, move |_| a.finish(None));
                    s.once(Ev::Error, move |p| {
                        b.finish(if let Payload::Error(e) = p { Some((*e).clone()) } else { None });
                    });
                } else {
                    this.finish(err);
                }
            }),
        );
        let this = self.clone();
        let only_write = FinishedOptions { readable: Some(false), writable: Some(true), ..Default::default() };
        eos(dst, &only_write, Box::new(move |err| this.finish(err)))
    }
}

