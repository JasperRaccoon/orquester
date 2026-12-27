//! Port of apps/daemon/src/boxes/remote/gui/shared-run.ts
//!
//! One install run that several callers wait on (two tabs opening at once). Each caller joins with its own abort signal and progress listener:
//! aborting leaves only that caller's wait, except that the last waiter leaving aborts the run itself (nobody wants it any more). A joiner first gets
//! the lines the run printed before it joined, so a second tab shows the log from the start.
use super::types::{BoxGuiInstallOptions, BoxGuiProgress};
use rt::abort::{AbortController, AbortSignal};
use rt::{Deferred, Error, Promise, Result};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::Future;
use std::rc::Rc;

const BACKLOG_LINES: usize = 400;

/// The lines a run printed, and who is told of the next.
#[derive(Default)]
struct RunLog {
    listeners: RefCell<Vec<(u64, BoxGuiProgress)>>,
    backlog: RefCell<VecDeque<String>>,
    next: Cell<u64>,
}
impl RunLog {
    /// Hands `listener` the lines printed so far, then each new one until [`Self::remove`].
    fn add(&self, listener: BoxGuiProgress) -> u64 {
        let printed = self.backlog.borrow().clone();
        for line in &printed {
            listener(line);
        }
        let id = self.next.get();
        self.next.set(id + 1);
        self.listeners.borrow_mut().push((id, listener));
        id
    }
    fn remove(&self, id: u64) {
        self.listeners.borrow_mut().retain(|(listener, _)| *listener != id);
    }
    fn emit(&self, line: &str) {
        {
            let mut backlog = self.backlog.borrow_mut();
            backlog.push_back(line.to_string());
            if backlog.len() > BACKLOG_LINES {
                backlog.pop_front();
            }
        }
        let ids: Vec<u64> = self.listeners.borrow().iter().map(|(id, _)| *id).collect();
        for id in ids {
            // One that left while the others were told is not told.
            let listener = self.listeners.borrow().iter().find(|(listener, _)| *listener == id).map(|(_, listener)| listener.clone());
            if let Some(listener) = listener {
                listener(line);
            }
        }
    }
}

/// A run and its waiters.
pub struct SharedRun<T: Clone + 'static> {
    /// The run's outcome, whoever waits.
    pub promise: Promise<Result<T>>,
    controller: AbortController,
    log: Rc<RunLog>,
    waiters: Cell<usize>,
    on_abandoned: Box<dyn Fn()>,
}
impl<T: Clone + 'static> SharedRun<T> {
    /// Starts `work(signal, progress)` now, as an async function called in TypeScript: up to its first wait before this returns. `on_abandoned`: the
    /// last waiter left and the run was told to stop.
    pub fn new<F: Future<Output = Result<T>> + 'static>(work: impl FnOnce(AbortSignal, BoxGuiProgress) -> F, on_abandoned: impl Fn() + 'static) -> Rc<Self> {
        let controller = AbortController::new();
        let log = Rc::new(RunLog::default());
        let printed = log.clone();
        let promise = rt::spawn(work(controller.signal(), Rc::new(move |line: &str| printed.emit(line))));
        Rc::new(Self { promise, controller, log, waiters: Cell::new(0), on_abandoned: Box::new(on_abandoned) })
    }
    /// True once nobody waits any more and the run was told to stop.
    pub fn abandoned(&self) -> bool {
        self.controller.signal().aborted()
    }
    /// Wait for the run: its outcome, or the signal's reason once aborted. `on_progress` gets the lines printed so far first.
    pub fn join(self: &Rc<Self>, options: BoxGuiInstallOptions) -> Promise<Result<T>> {
        let BoxGuiInstallOptions { signal, on_progress } = options;
        if let Some(reason) = signal.as_ref().and_then(AbortSignal::reason) {
            return Promise::resolved(Err(reason));
        }
        self.waiters.set(self.waiters.get() + 1);
        let listener = on_progress.map(|listener| self.log.add(listener));
        let outcome = Deferred::<Result<T>>::new();
        let aborting: Rc<Cell<Option<u64>>> = Rc::default();
        // Leaves once: false when this caller already did.
        let leave = {
            let (run, signal, aborting, left) = (self.clone(), signal.clone(), aborting.clone(), Cell::new(false));
            Rc::new(move || {
                if left.replace(true) {
                    return false;
                }
                run.waiters.set(run.waiters.get() - 1);
                if let Some(id) = listener {
                    run.log.remove(id);
                }
                if let (Some(signal), Some(id)) = (&signal, aborting.get()) {
                    signal.off(id);
                }
                true
            })
        };
        if let Some(signal) = &signal {
            let (run, leave, outcome) = (self.clone(), leave.clone(), outcome.clone());
            aborting.set(Some(signal.on_abort(move |reason| {
                if !leave() {
                    return;
                }
                if run.waiters.get() == 0 && !run.promise.is_settled() {
                    run.controller.abort_with(reason.clone());
                    (run.on_abandoned)();
                }
                outcome.reject(reason.clone());
            })));
        }
        let (promise, settled) = (self.promise.clone(), outcome.clone());
        rt::spawn(async move {
            let result = promise.await;
            if leave() {
                settled.resolve(result);
            }
        })
        .detach();
        outcome.promise()
    }
    /// Stop the run whoever waits (the box is gone).
    pub fn abort(&self, reason: Error) {
        if !self.promise.is_settled() {
            self.controller.abort_with(reason);
        }
    }
}
