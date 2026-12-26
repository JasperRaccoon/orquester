//! Port of apps/daemon/src/boxes/remote/gui/shared-run.ts
//!
//! One install run that several callers wait on (two tabs opening at once). Each caller joins with its own abort signal and progress listener:
//! aborting leaves only that caller's wait, except that the last waiter leaving aborts the run itself (nobody wants it any more). A joiner first gets
//! the lines the run printed before it joined, so a second tab shows the log from the start.
use super::types::{BoxGuiInstallOptions, BoxGuiProgress};
use rt::abort::{AbortController, AbortSignal};
use rt::{Error, Promise, Result};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::future::Future;
use std::rc::Rc;

const BACKLOG_LINES: usize = 400;

/// A run and its waiters.
pub struct SharedRun<T: Clone + 'static> {
    /// The run's outcome, whoever waits.
    pub promise: Promise<Result<T>>,
    controller: AbortController,
    listeners: RefCell<Vec<(u64, BoxGuiProgress)>>,
    backlog: RefCell<VecDeque<String>>,
    waiters: Cell<usize>,
    settled: Cell<bool>,
    on_abandoned: Box<dyn Fn()>,
}
impl<T: Clone + 'static> SharedRun<T> {
    /// Starts `work(signal, progress)` now, as an async function called in TypeScript: up to its first wait before this returns. `on_abandoned`: the
    /// last waiter left and the run was told to stop.
    pub fn new<F: Future<Output = Result<T>> + 'static>(work: impl FnOnce(AbortSignal, BoxGuiProgress) -> F, on_abandoned: impl Fn() + 'static) -> Rc<Self> {
        todo!()
    }
    /// True once nobody waits any more and the run was told to stop.
    pub fn abandoned(&self) -> bool {
        self.controller.signal().aborted()
    }
    /// Wait for the run: its outcome, or the signal's reason once aborted. `on_progress` gets the lines printed so far first.
    pub fn join(self: &Rc<Self>, options: BoxGuiInstallOptions) -> Promise<Result<T>> {
        todo!()
    }
    /// Stop the run whoever waits (the box is gone).
    pub fn abort(&self, reason: Error) {
        if !self.settled.get() {
            self.controller.abort_with(reason);
        }
    }
}
