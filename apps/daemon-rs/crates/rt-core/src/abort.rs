//! `AbortController` / `AbortSignal`.
use crate::error::{Error, Result};
use crate::promise::Deferred;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

type Listener = Rc<dyn Fn(&Error)>;

#[derive(Default)]
struct Inner {
    reason: RefCell<Option<Error>>,
    listeners: RefCell<Vec<(u64, Listener)>>,
    next: Cell<u64>,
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
        let inner = &self.signal.0;
        if inner.reason.borrow().is_some() {
            return;
        }
        *inner.reason.borrow_mut() = Some(reason.clone());
        let listeners = std::mem::take(&mut *inner.listeners.borrow_mut());
        for (_, l) in listeners {
            l(&reason);
        }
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
        let c = AbortController::new();
        for s in signals {
            if let Some(r) = s.reason() {
                c.abort_with(r);
                break;
            }
            let c = c.clone();
            s.on_abort(move |r| c.abort_with(r.clone()));
        }
        c.signal()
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
        }
        id
    }
    pub fn off(&self, id: u64) {
        self.0.listeners.borrow_mut().retain(|(i, _)| *i != id);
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
