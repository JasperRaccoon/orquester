//! Port of apps/daemon/src/ts-worker.ts
//!
//! Worker threads that run one of the daemon's own modules (image encoding, zip packing, unpacking) off the event loop. In TS the module
//! is a `.ts` file loaded with tsx registered; here it is an async function run on a thread with an event loop of its own, so it can use
//! everything `rt` offers. Messages are moved between the threads instead of cloned.
use rt::events::Emitter;
use rt::{Deferred, Env, Error, Promise, Result};
use std::any::Any;
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::rc::Rc;
use std::sync::Arc;
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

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
    stop: Arc<Notify>,
    /// `terminate` was called: nothing more is delivered but `exit`.
    terminated: Deferred<()>,
    /// The exit code, once the worker ended.
    ended: Deferred<i64>,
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
        self.0.terminated.resolve(());
        self.0.stop.notify_one();
        self.0.ended.promise()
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
    let (inbox, requests) = unbounded_channel();
    let (outbox, events) = unbounded_channel();
    let worker = Worker(Rc::new(WorkerInner {
        message: Emitter::new(),
        error: Emitter::new(),
        exit: Emitter::new(),
        inbox,
        stop: Arc::new(Notify::new()),
        terminated: Deferred::new(),
        ended: Deferred::new(),
    }));
    let (stop, env, posted) = (worker.0.stop.clone(), rt::env::all(), outbox.clone());
    let run = move || {
        adopt_env(env);
        let port = WorkerPort { inbox: requests, outbox: posted.clone() };
        let ran = catch_unwind(AssertUnwindSafe(|| {
            rt::runtime::run(async move {
                tokio::select! {
                    biased;
                    () = stop.notified() => Ok(()),
                    ended = module(port) => ended,
                }
            })
        }));
        end(&posted, ran.unwrap_or_else(|panic| Err(Error::new(panic_text(&*panic)))));
    };
    if let Err(error) = std::thread::Builder::new().name("ts-worker".to_owned()).stack_size(STACK_BYTES).spawn(run) {
        end(&outbox, Err(Error::node("Error", "ERR_WORKER_INIT_FAILED", format!("Worker initialization failure: {error}"))));
    }
    tokio::task::spawn_local(deliver(worker.0.clone(), events));
    worker
}

/// Node's default for a worker thread (`resourceLimits.stackSizeMb`).
const STACK_BYTES: usize = 4 * 1024 * 1024;

/// A worker starts with a copy of its owner's `process.env`.
fn adopt_env(env: Env) {
    for name in rt::env::all().into_keys() {
        rt::env::delete(&name);
    }
    for (name, value) in env {
        rt::env::set(name, value);
    }
}

/// The last events of a worker: its error, if any, and its exit.
fn end<Reply>(outbox: &UnboundedSender<WorkerEvent<Reply>>, ran: Result<()>) {
    let code = i64::from(ran.is_err());
    if let Err(error) = ran {
        let _ = outbox.send(WorkerEvent::Error(error));
    }
    let _ = outbox.send(WorkerEvent::Exit(code));
}

fn panic_text(panic: &(dyn Any + Send)) -> String {
    let text = panic.downcast_ref::<&str>().map(|text| (*text).to_owned()).or_else(|| panic.downcast_ref::<String>().cloned());
    text.unwrap_or_else(|| "the worker panicked".to_owned())
}

/// Emits what the thread sends, on the owner's loop, up to `exit`.
async fn deliver<Request, Reply: 'static>(worker: Rc<WorkerInner<Request, Reply>>, mut events: UnboundedReceiver<WorkerEvent<Reply>>) {
    let terminated = worker.terminated.promise();
    let code = loop {
        let event = tokio::select! {
            biased;
            () = terminated.clone() => break 1,
            event = events.recv() => event,
        };
        match event {
            Some(WorkerEvent::Message(reply)) => {
                worker.message.emit(&reply);
            }
            Some(WorkerEvent::Error(error)) => {
                if !worker.error.emit(&error) {
                    rt::tick::uncaught(&error);
                }
            }
            Some(WorkerEvent::Exit(code)) => break code,
            None => break 1,
        }
    };
    drop(events);
    worker.exit.emit(&code);
    worker.ended.resolve(code);
}

#[cfg(test)]
#[path = "ts_worker_test.rs"]
mod ts_worker_test;
