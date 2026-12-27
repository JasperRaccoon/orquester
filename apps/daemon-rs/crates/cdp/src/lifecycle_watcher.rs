//! `cdp/LifecycleWatcher.ts`: when a navigation is done.
use crate::errors::TimeoutError;
use crate::events::Subscriptions;
use crate::frame::Frame;
use crate::http_request::HTTPRequest;
use crate::http_response::HTTPResponse;
use rt::abort::AbortSignal;
use rt::time::{Timer, set_timeout};
use rt::{Deferred, Error, Promise, Result};
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// `PuppeteerLifeCycleEvent`: what a navigation waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PuppeteerLifeCycleEvent {
    /// `load`.
    Load,
    /// `domcontentloaded`.
    DomContentLoaded,
    /// `networkidle0`: no connection for 500 ms.
    NetworkIdle0,
    /// `networkidle2`: at most two connections for 500 ms.
    NetworkIdle2,
}

pub(crate) struct LifecycleWatcher {
    this: Weak<Self>,
    frame: Rc<Frame>,
    expected: Vec<&'static str>,
    initial_loader_id: String,
    navigation_request: RefCell<Option<HTTPRequest>>,
    response_received: RefCell<Option<Deferred<()>>>,
    subscriptions: Subscriptions,
    abort: Option<(AbortSignal, u64)>,
    timer: Option<Timer>,
    termination: Deferred<Error>,
    same_document: Deferred<()>,
    new_document: Deferred<()>,
    lifecycle: Deferred<()>,
    has_same_document_navigation: Cell<bool>,
    swapped: Cell<bool>,
}
impl LifecycleWatcher {
    /// It watches from now on, until it is dropped.
    pub(crate) fn new(frame: &Rc<Frame>, wait_until: &[PuppeteerLifeCycleEvent], timeout: i64, signal: Option<&AbortSignal>) -> Result<Rc<Self>> {
        let manager = frame.manager().ok_or_else(|| Error::new(format!("Attempted to use detached Frame '{}'.", frame.id())))?;
        let name = |event: &PuppeteerLifeCycleEvent| match event {
            PuppeteerLifeCycleEvent::Load => "load",
            PuppeteerLifeCycleEvent::DomContentLoaded => "DOMContentLoaded",
            PuppeteerLifeCycleEvent::NetworkIdle0 => "networkIdle",
            PuppeteerLifeCycleEvent::NetworkIdle2 => "networkAlmostIdle",
        };
        let termination = Deferred::new();
        let t = termination.clone();
        let abort = signal.map(|s| (s.clone(), s.on_abort(move |reason| _ = t.resolve(reason.clone()))));
        let t = termination.clone();
        let timed_out = move || _ = t.resolve(TimeoutError(format!("Navigation timeout of {timeout} ms exceeded")).into());
        let watcher = Rc::new_cyclic(|this| Self {
            this: this.clone(),
            frame: frame.clone(),
            expected: if wait_until.is_empty() { vec!["load"] } else { wait_until.iter().map(name).collect() },
            initial_loader_id: frame.loader_id.borrow().clone(),
            navigation_request: RefCell::default(),
            response_received: RefCell::default(),
            subscriptions: Subscriptions::default(),
            abort,
            timer: (timeout > 0).then(|| set_timeout(timeout, timed_out)),
            termination,
            same_document: Deferred::new(),
            new_document: Deferred::new(),
            lifecycle: Deferred::new(),
            has_same_document_navigation: Cell::new(false),
            swapped: Cell::new(false),
        });
        macro_rules! on {
            ($emitter:expr, |$w:ident, $e:ident| $body:expr) => {{
                let weak = watcher.this.clone();
                watcher.subscriptions.add($emitter.on(move |$e| {
                    if let Some($w) = weak.upgrade() {
                        $body;
                    }
                }));
            }};
        }
        on!(manager.lifecycle_event, |w, _e| w.check());
        on!(frame.events.navigated_within_document, |w, _e| {
            w.has_same_document_navigation.set(true);
            w.check()
        });
        on!(frame.events.navigated, |w, kind| if kind == "BackForwardCacheRestore" { w.on_swapped() } else { w.check() });
        on!(frame.events.swapped, |w, _e| w.on_swapped());
        on!(frame.events.swapped_by_activation, |w, _e| w.on_swapped());
        on!(frame.events.detached, |w, _e| w.termination.resolve(Error::new("Navigating frame was detached")));
        on!(manager.network.request, |w, request| w.on_request(request));
        on!(manager.network.response, |w, response| w.on_answer(&response.request()));
        on!(manager.network.request_failed, |w, request| w.on_answer(request));
        watcher.check();
        Ok(watcher)
    }
    fn on_request(&self, request: &HTTPRequest) {
        if !request.is_navigation_request() || !request.frame().is_some_and(|f| Rc::ptr_eq(&f, &self.frame)) {
            return;
        }
        let _old = self.navigation_request.replace(Some(request.clone()));
        let received = Deferred::new();
        let has_response = request.response().is_some();
        // There may be more than one navigation request.
        if let Some(old) = self.response_received.replace(Some(received.clone())) {
            old.resolve(());
        }
        if has_response {
            received.resolve(());
        }
    }
    fn on_answer(&self, request: &HTTPRequest) {
        let ours = self.navigation_request.borrow().as_ref().is_some_and(|r| r.id() == request.id());
        if let Some(received) = self.response_received.borrow().as_ref().filter(|_| ours) {
            received.resolve(());
        }
    }
    fn on_swapped(&self) {
        self.swapped.set(true);
        self.check();
    }
    fn check(&self) {
        if !has_all(&self.frame, &self.expected) {
            return;
        }
        self.lifecycle.resolve(());
        if self.has_same_document_navigation.get() {
            self.same_document.resolve(());
        }
        if self.swapped.get() || *self.frame.loader_id.borrow() != self.initial_loader_id {
            self.new_document.resolve(());
        }
    }
    /// It cannot be done any more: a timeout, an abort, or the frame went away.
    pub(crate) fn termination(&self) -> Promise<Error> {
        self.termination.promise()
    }
    pub(crate) fn same_document(&self) -> Promise<()> {
        self.same_document.promise()
    }
    pub(crate) fn new_document(&self) -> Promise<()> {
        self.new_document.promise()
    }
    pub(crate) fn lifecycle(&self) -> Promise<()> {
        self.lifecycle.promise()
    }
    pub(crate) async fn navigation_response(&self) -> Option<HTTPResponse> {
        let received = self.response_received.borrow().clone();
        if let Some(r) = received {
            r.promise().await;
        }
        let request = self.navigation_request.borrow().clone();
        request?.response()
    }
}
/// The frame, and every child that began to load, went through all of `expected`.
fn has_all(frame: &Frame, expected: &[&str]) -> bool {
    let done = expected.iter().all(|e| frame.lifecycle_events.borrow().contains(*e));
    done && frame.child_frames().iter().all(|c| !c.has_started_loading.get() || has_all(c, expected))
}
impl Drop for LifecycleWatcher {
    fn drop(&mut self) {
        if let Some((signal, id)) = &self.abort {
            signal.off(*id);
        }
        if let Some(t) = &self.timer {
            t.clear();
        }
    }
}
