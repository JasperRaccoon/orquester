//! `AbortController` / `AbortSignal`.
use crate::error::{Error, Result};
use crate::promise::Deferred;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

type Listener = Rc<dyn Fn(&Error)>;

#[derive(Default)]
struct Inner {
    reason: RefCell<Option<Error>>,
    listeners: RefCell<Vec<(u64, Listener)>>,
    next: Cell<u64>,
    /// Of an `any()` signal: the signals it follows, with its listener on each. Never `any()` signals themselves.
    sources: RefCell<Vec<(Weak<Inner>, u64)>>,
    follower: RefCell<Weak<Follower>>,
}

/// What an `any()` signal's sources know of it. As in Node they keep it alive only while it has listeners.
struct Follower {
    signal: Weak<Inner>,
    kept: RefCell<Option<Rc<Inner>>>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        for (source, id) in self.sources.take() {
            if let Some(source) = source.upgrade() {
                AbortSignal(source).off(id);
            }
        }
    }
}

#[derive(Clone, Default)]
pub struct AbortSignal(Rc<Inner>);

#[derive(Clone, Default)]
pub struct AbortController {
    signal: AbortSignal,
}

/// The `DOMException` an `abort()` without a reason carries.
pub fn abort_error() -> Error {
    Error::dom_exception("AbortError", "This operation was aborted").with_code("ABORT_ERR")
}

/// The `AbortError` Node's own APIs (streams, fs, timers, child processes) reject with when `signal` aborts.
pub fn node_abort_error(cause: Option<Error>) -> Error {
    let e = Error::named("AbortError", "The operation was aborted").with_code("ABORT_ERR");
    match cause {
        Some(c) => e.with_cause(c),
        None => e,
    }
}

impl AbortController {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn signal(&self) -> AbortSignal {
        self.signal.clone()
    }
    pub fn abort(&self) {
        self.abort_with(abort_error());
    }
    /// Runs every listener synchronously, in order. Only the first abort counts.
    pub fn abort_with(&self, reason: Error) {
        self.signal.abort_with(reason);
    }
}

/// As Node inspects it.
impl std::fmt::Debug for AbortSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AbortSignal").field("aborted", &self.aborted()).finish()
    }
}

impl AbortSignal {
    /// A signal nothing aborts.
    pub fn never() -> Self {
        Self::default()
    }
    /// `AbortSignal.timeout(ms)`.
    pub fn timeout(ms: i64) -> Self {
        let c = AbortController::new();
        let signal = c.signal();
        crate::time::set_timeout(ms, move || c.abort_with(Error::dom_exception("TimeoutError", "The operation was aborted due to timeout")));
        signal
    }
    /// `AbortSignal.any(signals)`.
    pub fn any(signals: &[AbortSignal]) -> Self {
        let any = Self::default();
        let mut sources = Vec::new();
        for s in signals {
            let of = s.0.sources.borrow();
            if of.is_empty() {
                sources.push(s.clone());
            } else {
                sources.extend(of.iter().filter_map(|(source, _)| source.upgrade().map(AbortSignal)));
            }
        }
        if let Some(reason) = signals.iter().chain(&sources).find_map(AbortSignal::reason) {
            any.abort_with(reason);
            return any;
        }
        let follower = Rc::new(Follower { signal: Rc::downgrade(&any.0), kept: RefCell::default() });
        *any.0.follower.borrow_mut() = Rc::downgrade(&follower);
        for s in sources {
            let follower = follower.clone();
            let id = s.on_abort(move |reason| {
                if let Some(signal) = follower.signal.upgrade() {
                    AbortSignal(signal).abort_with(reason.clone());
                }
            });
            any.0.sources.borrow_mut().push((Rc::downgrade(&s.0), id));
        }
        any
    }
    fn abort_with(&self, reason: Error) {
        if self.aborted() {
            return;
        }
        *self.0.reason.borrow_mut() = Some(reason.clone());
        let listeners = self.0.listeners.take();
        self.keep_alive(false);
        for (_, l) in listeners {
            l(&reason);
        }
    }
    /// Nothing to do for a signal `any()` did not make, or whose sources are all gone.
    fn keep_alive(&self, keep: bool) {
        if let Some(follower) = self.0.follower.borrow().upgrade() {
            *follower.kept.borrow_mut() = keep.then(|| self.0.clone());
        }
    }
    pub fn aborted(&self) -> bool {
        self.0.reason.borrow().is_some()
    }
    pub fn reason(&self) -> Option<Error> {
        self.0.reason.borrow().clone()
    }
    pub fn throw_if_aborted(&self) -> Result<()> {
        self.reason().map_or(Ok(()), Err)
    }
    /// `addEventListener("abort", f, { once: true })`. As in JS, an already-aborted signal never calls it.
    pub fn on_abort(&self, f: impl Fn(&Error) + 'static) -> u64 {
        let id = self.0.next.get();
        self.0.next.set(id + 1);
        if !self.aborted() {
            self.0.listeners.borrow_mut().push((id, Rc::new(f)));
            self.keep_alive(true);
        }
        id
    }
    pub fn off(&self, id: u64) {
        let mut listeners = self.0.listeners.borrow_mut();
        let Some(at) = listeners.iter().position(|(i, _)| *i == id) else { return };
        let removed = listeners.remove(at);
        let last = listeners.is_empty();
        drop(listeners);
        if last {
            self.keep_alive(false);
        }
        // Last, with nothing borrowed: a listener may own the only handle of a signal that takes its own off here.
        drop(removed);
    }
    /// Resolves with the reason once aborted (at once if it already is).
    pub async fn wait(&self) -> Error {
        if let Some(r) = self.reason() {
            return r;
        }
        let d = Deferred::new();
        let p = d.promise();
        struct Off<'a>(&'a AbortSignal, u64);
        impl Drop for Off<'_> {
            fn drop(&mut self) {
                self.0.off(self.1);
            }
        }
        let _off = Off(self, self.on_abort(move |r| {
            d.resolve(r.clone());
        }));
        p.await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dropped_any_signal_leaves_nothing_on_its_sources() {
        let (life, call) = (AbortController::new(), AbortController::new());
        let left = || life.signal.0.listeners.borrow().len();
        let any = AbortSignal::any(&[call.signal(), life.signal()]);
        let id = any.on_abort(|_| {});
        any.off(id);
        assert_eq!(left(), 1);
        drop(any);
        assert_eq!(left(), 0);
        // One whose other source aborted, and which another listener of the source owns.
        let any = AbortSignal::any(&[call.signal(), life.signal()]);
        any.on_abort(|_| {});
        let owner = life.signal().on_abort(move |_| assert!(any.aborted()));
        call.abort();
        assert_eq!(left(), 2);
        life.signal().off(owner);
        assert_eq!(left(), 0);
    }
}
