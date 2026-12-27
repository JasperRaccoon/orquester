//! The compute rules every session of a model shares: one native call at a time, in the order asked.
use crate::errors::error;
use crate::ffi::{Ptr, SetAbort};
use crate::native::NativeSession;
use rt_core::promise::tick;
use rt_core::abort::AbortSignal;
use rt_core::{Deferred, Error, Promise, Result, blocking, spawn};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

enum Job {
    Grant(Deferred<()>),
    Do(Box<dyn FnOnce()>),
}
/// The package's `Mutex`: a first-come queue, plus the lease a live stream holds on the model.
#[derive(Default)]
pub(crate) struct Lock {
    busy: Cell<bool>,
    queue: RefCell<VecDeque<Job>>,
    /// A stream occupies the model from its begin to its finalize or reset.
    pub stream_active: Cell<bool>,
}
impl Lock {
    /// Takes the next place in the queue; settles when it is this caller's turn.
    fn enqueue(&self) -> Promise<()> {
        if !self.busy.replace(true) {
            return Promise::resolved(());
        }
        let turn = Deferred::new();
        self.queue.borrow_mut().push_back(Job::Grant(turn.clone()));
        turn.promise()
    }
    fn release(&self) {
        loop {
            let next = self.queue.borrow_mut().pop_front();
            match next {
                Some(Job::Do(f)) => f(),
                Some(Job::Grant(turn)) => {
                    turn.resolve(());
                    return;
                }
                None => return self.busy.set(false),
            }
        }
    }
    /// `deferFree`: runs `f` once every call asked for before now has ended.
    pub fn after_calls(&self, f: impl FnOnce() + 'static) {
        match self.busy.get() {
            true => self.queue.borrow_mut().push_back(Job::Do(Box::new(f))),
            false => f(),
        }
    }
}

/// The package's `SessionCore`: one native session under its model's rules.
pub(crate) struct Core {
    native: RefCell<Option<Arc<NativeSession>>>,
    pub lock: Rc<Lock>,
    set_abort: SetAbort,
    /// The call a worker thread is running on this session.
    in_flight: Cell<Option<&'static str>>,
}
impl Core {
    pub fn new(native: NativeSession, lock: Rc<Lock>, set_abort: SetAbort) -> Rc<Self> {
        Rc::new(Self { native: RefCell::new(Some(Arc::new(native))), lock, set_abort, in_flight: Cell::new(None) })
    }
    pub fn handle(&self) -> Result<Arc<NativeSession>> {
        self.native.borrow().clone().ok_or_else(disposed)
    }
    /// A read touches the session, so not while a call is running on it.
    pub fn assert_not_computing(&self, what: &str) -> Result<()> {
        match self.in_flight.get() {
            Some(call) => Err(error("TranscribeError", format!("cannot read {what} while {call} is in flight; await it first"))),
            None => Ok(()),
        }
    }
    /// Runs `body` in this session's turn, to its end even if the caller stops waiting. Refuses a
    /// disposed session, then a model with a live stream (`Busy`, naming `busy_op`); `None` is that stream.
    pub async fn exclusive<T: Clone + 'static>(self: &Rc<Self>, busy_op: Option<&'static str>, body: impl Future<Output = Result<T>> + 'static) -> Result<T> {
        let (core, turn) = (self.clone(), self.lock.enqueue());
        let work = async move {
            turn.await;
            // As a promise callback would: after what the caller does next.
            tick().await;
            let refused = busy_op.and_then(|op| match (core.native.borrow().is_none(), core.lock.stream_active.get()) {
                (true, _) => Some(disposed()),
                (_, true) => Some(busy_error(op)),
                _ => None,
            });
            let out = match refused {
                Some(e) => {
                    drop(body);
                    Err(e)
                }
                None => body.await,
            };
            core.lock.release();
            out
        };
        spawn(work).await
    }
    /// One native call on a worker thread, cancelled by `signal`; only inside `exclusive`.
    pub async fn call<T: Send + 'static>(
        &self,
        kind: &'static str,
        signal: Option<&AbortSignal>,
        native: &Arc<NativeSession>,
        f: impl FnOnce(Ptr) -> T + Send + 'static,
    ) -> Result<T> {
        let abort = signal.map(|signal| {
            let flag = Arc::new(AtomicBool::new(signal.aborted()));
            let on_abort = flag.clone();
            let id = signal.on_abort(move |_| on_abort.store(true, Ordering::Relaxed));
            // SAFETY: `flag` lives in the closure below until the call has returned, and the callback
            // is only used during it. The model's lock keeps any other call away.
            unsafe { (self.set_abort)(native.ptr, Some(abort_requested), Arc::as_ptr(&flag).cast_mut().cast()) };
            (signal, id, flag)
        });
        self.in_flight.set(Some(kind));
        let (session, flag) = (native.clone(), abort.as_ref().map(|a| a.2.clone()));
        let out = blocking(move || {
            let _alive = flag;
            Ok(f(session.ptr))
        })
        .await;
        self.in_flight.set(None);
        if let Some((signal, id, _)) = abort {
            // SAFETY: the call has returned; this drops the pointer to `flag`.
            unsafe { (self.set_abort)(native.ptr, None, std::ptr::null_mut()) };
            signal.off(id);
        }
        out
    }
    /// Refuses new calls at once and frees the session after those already asked for, then runs `after`.
    /// False when it was disposed already.
    pub fn dispose(&self, after: impl FnOnce() + 'static) -> bool {
        let Some(native) = self.native.take() else { return false };
        self.lock.after_calls(move || {
            drop(native);
            after();
        });
        true
    }
}

unsafe extern "C" fn abort_requested(flag: *mut c_void) -> bool {
    // SAFETY: `call` passes a flag that outlives the call.
    unsafe { &*flag.cast::<AtomicBool>() }.load(Ordering::Relaxed)
}
fn disposed() -> Error {
    error("TranscribeError", "session has been disposed")
}
fn busy_error(op: &str) -> Error {
    let text = format!(
        "cannot {op}: a stream is active on this model. The C library allows one run / batch / active stream in flight per model across all \
         sessions — finalize or reset the stream first, or use a separate model."
    );
    error("Busy", text)
}
/// The samples as a worker thread can hold them; refuses none at all.
pub(crate) fn samples(pcm: &[f32]) -> Result<Vec<f32>> {
    match pcm {
        [] => Err(error("TranscribeError", "PCM is empty")),
        _ => Ok(pcm.to_vec()),
    }
}
