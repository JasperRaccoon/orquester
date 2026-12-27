//! `fs.watch`. What the system tells comes from `inotify` or, on macOS, `fsevents`.
use super::sync;
use rt_core::abort::node_abort_error;
use rt_core::error::{errno_code, uv_message};
use rt_core::events::{Emitter, Subscription};
use rt_core::abort::AbortSignal;
use rt_core::{Error, Result, next_tick, tick};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use tokio::sync::Notify;

#[cfg(target_os = "macos")]
#[path = "watch_fsevents.rs"]
mod fsevents;
#[cfg(target_os = "linux")]
#[path = "watch_inotify.rs"]
mod inotify;
#[cfg(target_os = "macos")]
use fsevents::Native;
#[cfg(target_os = "linux")]
use inotify::{Native, Recursive};

/// What a watcher tells: `(eventType, filename)`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FsEvent {
    /// `"rename"` (made, gone, moved) or `"change"`.
    pub event_type: &'static str,
    /// Relative to the watched directory; its own base name for the watched thing itself.
    pub filename: String,
}
/// Options of `watch`. There is no `persistent`: a watcher never keeps the daemon alive.
#[derive(Clone, Default)]
pub struct WatchOptions {
    /// Everything below too.
    pub recursive: bool,
    /// An abort closes the watcher.
    pub signal: Option<AbortSignal>,
}

// --- the watchers --------------------------------------------------------------------------------

/// `UVException` of the watch call.
fn watch_error(errno: i32, path: Option<&str>) -> Error {
    let code = errno_code(errno).unwrap_or("UNKNOWN");
    let text = if errno == libc::ENOSPC { "System limit for number of file watchers reached" } else { uv_message(code) };
    let of = path.map(|p| format!(" '{p}'")).unwrap_or_default();
    let e = Error::new(format!("{code}: {text}, watch{of}")).with_prop("errno", -errno).with_prop("syscall", "watch").with_code(code);
    match path {
        Some(path) => e.with_prop("path", path).with_prop("filename", path),
        None => e,
    }
}
struct Events {
    change: Emitter<FsEvent>,
    error: Emitter<Error>,
    close: Emitter<()>,
}
impl Events {
    fn failed(&self, e: &Error) {
        if !self.error.emit(e) {
            tick::uncaught(e);
        }
    }
}
enum Kind {
    Native(RefCell<Option<Rc<Native>>>),
    /// macOS watches a whole tree by itself.
    #[cfg(target_os = "linux")]
    Recursive(Rc<Recursive>),
}
/// `fs.FSWatcher`. Watches until `close`, also when every handle to it is dropped.
#[derive(Clone)]
pub struct FsWatcher {
    events: Rc<Events>,
    kind: Rc<Kind>,
}
impl std::fmt::Debug for FsWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FsWatcher")
    }
}
/// `watch(path, options, listener)`. Err: there is nothing to watch, or no watches left (`ENOSPC`).
pub fn watch(path: &str, options: WatchOptions, listener: impl Fn(&FsEvent) + 'static) -> Result<FsWatcher> {
    sync::valid(path, "path")?;
    let events = Rc::new(Events { change: Emitter::new(), error: Emitter::new(), close: Emitter::new() });
    #[cfg(target_os = "linux")]
    let kind = if options.recursive {
        Kind::Recursive(Recursive::start(path, events.clone())?)
    } else {
        let e = events.clone();
        Kind::Native(RefCell::new(Some(Native::start(path, Box::new(move |event| {
            e.change.emit(event);
        }))?)))
    };
    #[cfg(target_os = "macos")]
    let kind = Kind::Native(RefCell::new(Some(Native::start(path, options.recursive, events.clone())?)));
    events.change.on(listener);
    let watcher = FsWatcher { events, kind: Rc::new(kind) };
    // The watcher is what keeps itself: `close` breaks the circle.
    let alive = watcher.clone();
    watcher.on_close(move || drop(alive.clone()));
    if let Some(signal) = options.signal {
        let w = watcher.clone();
        if signal.aborted() {
            next_tick(move || w.close());
        } else {
            let id = signal.on_abort(move |_| w.close());
            watcher.on_close(move || signal.off(id));
        }
    }
    Ok(watcher)
}
impl FsWatcher {
    /// `on("change", (eventType, filename) => …)`.
    pub fn on_change(&self, f: impl Fn(&FsEvent) + 'static) -> Subscription {
        self.events.change.on(f)
    }
    /// `on("error", f)`: a directory below could not be read. Without a listener it is an uncaught error.
    pub fn on_error(&self, f: impl Fn(&Error) + 'static) -> Subscription {
        self.events.error.on(f)
    }
    /// `on("close", f)`.
    pub fn on_close(&self, f: impl Fn() + 'static) -> Subscription {
        self.events.close.on(move |()| f())
    }
    /// `watcher.close()`: no event comes after it but `close`.
    pub fn close(&self) {
        let finish = |events: &Rc<Events>| {
            events.close.emit(&());
            events.close.remove_all();
            events.change.remove_all();
        };
        match &*self.kind {
            Kind::Native(native) => {
                let Some(native) = native.borrow_mut().take() else { return };
                // It failed, and said so instead.
                #[cfg(target_os = "macos")]
                if native.closed.get() {
                    return;
                }
                native.close();
                let events = self.events.clone();
                next_tick(move || finish(&events));
            }
            #[cfg(target_os = "linux")]
            Kind::Recursive(r) => {
                if r.close() {
                    finish(&self.events);
                }
            }
        }
    }
}

// --- the iterator --------------------------------------------------------------------------------

/// `fsPromises.watch(path, options)`: starts watching at the first `next`.
/// `while let Some(event) = events.next().await` is `for await`; dropping it stops watching.
pub fn watch_events(path: &str, options: WatchOptions) -> WatchEvents {
    WatchEvents { path: path.to_owned(), options, state: None, over: false }
}
/// From `watch_events`.
pub struct WatchEvents {
    path: String,
    options: WatchOptions,
    state: Option<(FsWatcher, Rc<Queue>)>,
    over: bool,
}
#[derive(Default)]
struct Queue {
    events: RefCell<VecDeque<Result<FsEvent>>>,
    more: Notify,
}
/// Node drops events beyond this many waiting.
const MAX_QUEUE: usize = 2048;
impl WatchEvents {
    fn start(&self) -> Result<(FsWatcher, Rc<Queue>)> {
        if let Some(signal) = self.options.signal.as_ref().filter(|s| s.aborted()) {
            return Err(node_abort_error(signal.reason()));
        }
        let queue = Rc::new(Queue::default());
        let q = queue.clone();
        let options = WatchOptions { signal: None, ..self.options.clone() };
        let watcher = watch(&self.path, options, move |event| {
            let mut events = q.events.borrow_mut();
            if events.len() < MAX_QUEUE {
                events.push_back(Ok(event.clone()));
            }
            q.more.notify_one();
        })?;
        let q = queue.clone();
        watcher.on_error(move |e| {
            q.events.borrow_mut().push_back(Err(e.clone()));
            q.more.notify_one();
        });
        Ok((watcher, queue))
    }
    /// `(await iterator.next()).value`; an abort is an `AbortError`, after which there is `None`.
    pub async fn next(&mut self) -> Option<Result<FsEvent>> {
        if self.over {
            return None;
        }
        if self.state.is_none() {
            match self.start() {
                Ok(state) => self.state = Some(state),
                Err(e) => return self.fail(e),
            }
        }
        let queue = self.state.as_ref()?.1.clone();
        loop {
            let next = queue.events.borrow_mut().pop_front();
            match next {
                Some(Ok(event)) => return Some(Ok(event)),
                Some(Err(e)) => return self.fail(e),
                None => {}
            }
            let Some(signal) = self.options.signal.clone() else {
                queue.more.notified().await;
                continue;
            };
            if signal.aborted() {
                return self.fail(node_abort_error(signal.reason()));
            }
            let q = queue.clone();
            let id = signal.on_abort(move |_| q.more.notify_one());
            queue.more.notified().await;
            signal.off(id);
        }
    }
    fn fail(&mut self, e: Error) -> Option<Result<FsEvent>> {
        self.close();
        Some(Err(e))
    }
    /// `iterator.return()`.
    pub fn close(&mut self) {
        self.over = true;
        if let Some((watcher, _)) = self.state.take() {
            watcher.close();
        }
    }
}
impl Drop for WatchEvents {
    fn drop(&mut self) {
        self.close();
    }
}
