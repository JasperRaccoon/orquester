//! Port of apps/daemon/src/ts-worker.ts
//!
//! Worker threads that run one of the daemon's own modules (image encoding, zip packing, unpacking) off the event loop. In TS the module
//! is a `.ts` file loaded with tsx registered; here it is an async function run on a thread with an event loop of its own, so it can use
//! everything `rt` offers. Messages are moved between the threads instead of cloned.
use rt::events::Emitter;
use rt::{Error, Promise, Result};
use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

/// What the thread tells its owner.
enum WorkerEvent<Reply> {
    Message(Reply),
    Error(Error),
    Exit(i64),
}

/// The worker's side: TS `parentPort`.
pub struct WorkerPort<Request, Reply> {
    inbox: UnboundedReceiver<Request>,
    outbox: UnboundedSender<WorkerEvent<Reply>>,
}
impl<Request: Send + 'static, Reply: Send + 'static> WorkerPort<Request, Reply> {
    /// The next message, in order; `None` when the owner is gone. TS `parentPort.on("message", …)`.
    pub async fn next(&mut self) -> Option<Request> {
        self.inbox.recv().await
    }
    /// Sends `reply` to the owner; dropped once the worker is terminated.
    pub fn post_message(&self, reply: Reply) {
        let _ = self.outbox.send(WorkerEvent::Message(reply));
    }
}

/// The owner's side of a running worker thread. Clones are the same worker. Its events come on later ticks: attach listeners before the
/// next `.await`. Dropping every clone does not end it.
pub struct Worker<Request, Reply>(Rc<WorkerInner<Request, Reply>>);
struct WorkerInner<Request, Reply> {
    message: Emitter<Reply>,
    error: Emitter<Error>,
    exit: Emitter<i64>,
    inbox: UnboundedSender<Request>,
    /// Wakes the thread to drop its module at its next wait.
    stop: Arc<tokio::sync::Notify>,
    /// The exit code, once the worker ended.
    ended: rt::Deferred<i64>,
}
impl<Request, Reply> Clone for Worker<Request, Reply> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}
impl<Request: Send + 'static, Reply: Send + 'static> Worker<Request, Reply> {
    /// "message": what the module posted.
    pub fn message(&self) -> &Emitter<Reply> {
        &self.0.message
    }
    /// "error": the module failed or panicked; `exit` with code 1 follows.
    pub fn error(&self) -> &Emitter<Error> {
        &self.0.error
    }
    /// "exit": the last event, with the exit code: 0 when the module returned, 1 when it failed or was terminated.
    pub fn exit(&self) -> &Emitter<i64> {
        &self.0.exit
    }
    /// Queues `request` for the module; dropped once the worker ended.
    pub fn post_message(&self, request: Request) {
        let _ = self.0.inbox.send(request);
    }
    /// Ends the worker: nothing it still posts is delivered, `exit` comes with code 1, and the promise answers the exit code. A module
    /// that is computing is not interrupted (Node ends it there); its thread ends at its next wait.
    pub fn terminate(&self) -> Promise<i64> {
        todo!()
    }
    /// No effect: a thread never keeps the daemon alive.
    pub fn ref_(&self) {}
    /// No effect: a thread never keeps the daemon alive.
    pub fn unref(&self) {}
}

/// A worker thread running `module`. TS's `WorkerOptions` have no counterpart: no caller passes any. Fails to start as Node does: with an
/// `error` event.
pub fn start_ts_worker<Request, Reply, F>(module: impl FnOnce(WorkerPort<Request, Reply>) -> F + Send + 'static) -> Worker<Request, Reply>
where
    Request: Send + 'static,
    Reply: Send + 'static,
    F: Future<Output = Result<()>> + 'static,
{
    todo!()
}
