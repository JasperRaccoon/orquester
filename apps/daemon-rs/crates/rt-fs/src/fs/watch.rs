//! `fs.watch`, over inotify as libuv does it: one descriptor for the event loop, one watch for each directory or file.
use super::sync;
use super::types::Stats;
use crate::path;
use rt_core::abort::node_abort_error;
use rt_core::error::{errno_code, uv_message};
use rt_core::events::{Emitter, Subscription};
use rt_core::abort::AbortSignal;
use rt_core::{Error, Result, next_tick, tick};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::rc::{Rc, Weak};
use tokio::io::unix::AsyncFd;
use tokio::sync::Notify;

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

// --- inotify -------------------------------------------------------------------------------------

/// The watches of this thread's event loop. Lives while there is one.
struct Hub {
    fd: AsyncFd<OwnedFd>,
    watches: RefCell<HashMap<i32, Watch>>,
}
struct Watch {
    /// The base name of the path first watched through it.
    name: String,
    listeners: Vec<Weak<Native>>,
}
thread_local!(static HUB: RefCell<Option<Rc<Hub>>> = const { RefCell::new(None) });

const MASK: u32 = libc::IN_ATTRIB
    | libc::IN_CREATE
    | libc::IN_MODIFY
    | libc::IN_DELETE
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO;

/// Forgets the hub with the task that reads it, and so with its runtime.
struct Running;
impl Drop for Running {
    fn drop(&mut self) {
        let _ = HUB.try_with(|h| h.take());
    }
}
impl Hub {
    fn get() -> Result<Rc<Self>, i32> {
        if let Some(hub) = HUB.with_borrow(Clone::clone) {
            return Ok(hub);
        }
        // SAFETY: a new descriptor, owned here alone.
        let fd = unsafe {
            let fd = libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC);
            if fd < 0 {
                return Err(crate::errors::last_errno());
            }
            OwnedFd::from_raw_fd(fd)
        };
        // SAFETY: an OwnedFd is the same open descriptor for as long as it lives.
        let fd = unsafe { AsyncFd::register(fd) }.map_err(|e| std::io::Error::from(e).raw_os_error().unwrap_or(libc::EIO))?;
        let hub = Rc::new(Self { fd, watches: RefCell::default() });
        HUB.set(Some(hub.clone()));
        tokio::task::spawn_local(Self::run(hub.clone(), Running));
        Ok(hub)
    }
    async fn run(self: Rc<Self>, _running: Running) {
        let mut buffer = [0u8; 4096];
        while !self.watches.borrow().is_empty() {
            let Ok(mut ready) = self.fd.readable().await else { return };
            let read = ready.try_io(|fd| {
                // SAFETY: the buffer is passed with its own length.
                let n = unsafe { libc::read(fd.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
                usize::try_from(n).map_err(|_| std::io::Error::last_os_error())
            });
            let n = match read {
                Ok(Ok(n)) => n,
                Ok(Err(e)) if e.raw_os_error() == Some(libc::EINTR) => continue,
                Ok(Err(_)) => return,
                Err(_would_block) => continue,
            };
            self.dispatch(&buffer[..n]);
            // Whatever the listeners queued runs between batches, as between two turns of Node's loop.
            tokio::task::yield_now().await;
        }
    }
    fn dispatch(&self, mut events: &[u8]) {
        const HEAD: usize = size_of::<libc::inotify_event>();
        while events.len() >= HEAD {
            let word = |at: usize| u32::from_ne_bytes([events[at], events[at + 1], events[at + 2], events[at + 3]]);
            let (wd, mask, len) = (word(0).cast_signed(), word(4), word(12) as usize);
            let name = &events[HEAD..HEAD + len];
            let name = name.split(|b| *b == 0).next().unwrap_or_default();
            let heard = self.watches.borrow().get(&wd).map(|w| (w.name.clone(), w.listeners.clone()));
            events = &events[HEAD + len..];
            // None: what is left of a watch already taken off.
            let Some((own_name, listeners)) = heard else { continue };
            let filename = if len == 0 { own_name } else { String::from_utf8_lossy(name).into_owned() };
            let event_type = if mask & !(libc::IN_ATTRIB | libc::IN_MODIFY) != 0 { "rename" } else { "change" };
            let event = FsEvent { event_type, filename };
            for native in listeners.iter().filter_map(Weak::upgrade).filter(|n| !n.closed.get()) {
                (native.listener)(&event);
            }
        }
    }
    fn raw(&self) -> RawFd {
        self.fd.get_ref().as_raw_fd()
    }
}

/// One `FSEvent` handle.
struct Native {
    hub: Rc<Hub>,
    wd: i32,
    closed: Cell<bool>,
    listener: Box<dyn Fn(&FsEvent)>,
}
impl Native {
    fn start(path: &str, listener: Box<dyn Fn(&FsEvent)>) -> Result<Rc<Self>> {
        let watched = || -> Result<Rc<Self>, i32> {
            let hub = Hub::get()?;
            let name = CString::new(path).map_err(|_| libc::EINVAL)?;
            // SAFETY: a NUL-terminated path.
            let wd = unsafe { libc::inotify_add_watch(hub.raw(), name.as_ptr(), MASK) };
            if wd < 0 {
                return Err(crate::errors::last_errno());
            }
            let native = Rc::new(Self { hub: hub.clone(), wd, closed: Cell::new(false), listener });
            let own_name = || path.rsplit('/').next().unwrap_or(path).to_owned();
            let mut watches = hub.watches.borrow_mut();
            let watch = watches.entry(wd).or_insert_with(|| Watch { name: own_name(), listeners: Vec::new() });
            watch.listeners.push(Rc::downgrade(&native));
            Ok(native)
        };
        watched().map_err(|errno| {
            let code = errno_code(errno).unwrap_or("UNKNOWN");
            let text = if errno == libc::ENOSPC { "System limit for number of file watchers reached" } else { uv_message(code) };
            Error::new(format!("{code}: {text}, watch '{path}'"))
                .with_prop("errno", -errno)
                .with_prop("syscall", "watch")
                .with_code(code)
                .with_prop("path", path)
                .with_prop("filename", path)
        })
    }
    fn close(self: &Rc<Self>) {
        if self.closed.replace(true) {
            return;
        }
        let mut watches = self.hub.watches.borrow_mut();
        let Some(watch) = watches.get_mut(&self.wd) else { return };
        watch.listeners.retain(|l| !std::ptr::eq(l.as_ptr(), Rc::as_ptr(self)));
        if watch.listeners.is_empty() {
            watches.remove(&self.wd);
            // SAFETY: plain system call; the kernel answers with an event that wakes the reader.
            unsafe { libc::inotify_rm_watch(self.hub.raw(), self.wd) };
        }
    }
}

// --- the watchers --------------------------------------------------------------------------------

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
    let kind = if options.recursive {
        Kind::Recursive(Recursive::start(path, events.clone())?)
    } else {
        let e = events.clone();
        Kind::Native(RefCell::new(Some(Native::start(path, Box::new(move |event| {
            e.change.emit(event);
        }))?)))
    };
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
                native.close();
                let events = self.events.clone();
                next_tick(move || finish(&events));
            }
            Kind::Recursive(r) => {
                if r.close() {
                    finish(&self.events);
                }
            }
        }
    }
}

/// Node's `internal/fs/recursive_watch`: a watch for each directory and link, and the state of every path to tell what
/// an event was about.
struct Recursive {
    events: Rc<Events>,
    root: String,
    closed: Cell<bool>,
    /// Every path below the root that was there at the start or has been told.
    entries: RefCell<HashSet<String>>,
    links: RefCell<HashSet<String>>,
    watchers: RefCell<HashMap<String, Rc<Native>>>,
}
impl Recursive {
    fn start(path: &str, events: Rc<Events>) -> Result<Rc<Self>> {
        let root = path::resolve(&[path]);
        let named = |e: Error| e.with_prop("filename", root.as_str());
        let stats = sync::stat(&root).map_err(named)?;
        let this = Rc::new(Self {
            events,
            root: root.clone(),
            closed: Cell::new(false),
            entries: RefCell::default(),
            links: RefCell::default(),
            watchers: RefCell::default(),
        });
        let started = if stats.is_directory() { this.scan(&root, true) } else { this.watch_root_file() };
        if let Err(e) = started {
            this.close();
            return Err(named(e));
        }
        Ok(this)
    }
    /// Whether it was open.
    fn close(&self) -> bool {
        if self.closed.replace(true) {
            return false;
        }
        self.watchers.take().values().for_each(Native::close);
        self.entries.take();
        self.links.take();
        true
    }
    fn emit(&self, event_type: &'static str, file: &str) {
        self.events.change.emit(&FsEvent { event_type, filename: path::relative(&self.root, file) });
    }
    fn forget(&self, file: &str) {
        let below = format!("{file}/");
        let gone = |f: &String| f == file || f.starts_with(&below);
        self.entries.borrow_mut().retain(|f| !gone(f));
        self.links.borrow_mut().retain(|f| !gone(f));
        self.watchers.borrow_mut().retain(|f, native| {
            if gone(f) {
                native.close();
            }
            !gone(f)
        });
    }
    /// False: it is not there any more.
    fn watch(self: &Rc<Self>, file: &str, on_change: impl Fn(&Rc<Self>, &FsEvent) + 'static) -> Result<bool> {
        if self.closed.get() {
            return Ok(false);
        }
        if self.watchers.borrow().contains_key(file) {
            return Ok(true);
        }
        let weak = Rc::downgrade(self);
        let listener = move |event: &FsEvent| {
            if let Some(this) = weak.upgrade() {
                on_change(&this, event);
            }
        };
        match Native::start(file, Box::new(listener)) {
            Ok(native) => {
                self.watchers.borrow_mut().insert(file.to_owned(), native);
                Ok(true)
            }
            Err(e) if e.code() == Some("ENOENT") && file != self.root => Ok(false),
            Err(e) => Err(e),
        }
    }
    /// Watches a directory and takes in the entries not known yet.
    fn scan(self: &Rc<Self>, folder: &str, initial: bool) -> Result<()> {
        let dir = folder.to_owned();
        if !self.watch(folder, move |this, event| this.report(this.on_folder_event(&dir, &event.filename)))? {
            self.forget(folder);
            return Ok(());
        }
        let entries = match sync::readdir_types(folder) {
            Ok(entries) => entries,
            Err(e) if matches!(e.code(), Some("ENOENT" | "ENOTDIR")) => {
                if folder == self.root && initial {
                    return Err(e);
                }
                if !initial && !self.closed.get() {
                    self.emit("rename", folder);
                }
                self.forget(folder);
                return Ok(());
            }
            Err(e) => {
                self.events.failed(&e);
                return Ok(());
            }
        };
        for entry in entries {
            if self.closed.get() {
                break;
            }
            let file = path::join(&[folder, &entry.name]);
            if !self.entries.borrow().contains(&file) {
                self.add(&file, entry.is_symbolic_link(), entry.is_directory(), initial)?;
            }
        }
        Ok(())
    }
    fn add(self: &Rc<Self>, file: &str, is_link: bool, is_dir: bool, initial: bool) -> Result<()> {
        self.entries.borrow_mut().insert(file.to_owned());
        if !initial {
            self.emit("rename", file);
        }
        if is_link {
            // What it points at is watched, and a change there told as a `rename` of the link.
            self.links.borrow_mut().insert(file.to_owned());
            let link = file.to_owned();
            if !self.watch(file, move |this, _| this.emit("rename", &link))? {
                self.forget(file);
            }
        } else if is_dir {
            self.scan(file, initial)?;
        }
        Ok(())
    }
    /// Node throws these out of the event's callback.
    fn report(&self, r: Result<()>) {
        if let Err(e) = r {
            tick::uncaught(&e);
        }
    }
    fn on_folder_event(self: &Rc<Self>, folder: &str, filename: &str) -> Result<()> {
        if self.closed.get() {
            return Ok(());
        }
        let file = path::join(&[folder, filename]);
        if self.entries.borrow().contains(&file) {
            return self.on_entry_event(&file);
        }
        if let Some(stats) = sync::lstat_opt(&file)? {
            self.add(&file, stats.is_symbolic_link(), stats.is_directory(), false)?;
        } else if folder == self.root && sync::stat_opt(folder)?.is_none() {
            self.emit("rename", folder);
            self.forget(folder);
        }
        Ok(())
    }
    /// Something happened to a known entry: its state now says what.
    fn on_entry_event(self: &Rc<Self>, file: &str) -> Result<()> {
        if self.closed.get() {
            return Ok(());
        }
        let stats: Option<Stats> = sync::stat_opt(file)?;
        match stats {
            None => {
                self.emit("rename", file);
                self.forget(file);
            }
            Some(_) if self.links.borrow().contains(file) => self.emit("rename", file),
            Some(s) if s.is_directory() => self.scan(file, false)?,
            Some(_) => self.emit("change", file),
        }
        Ok(())
    }
    fn watch_root_file(self: &Rc<Self>) -> Result<()> {
        let file = self.root.clone();
        self.entries.borrow_mut().insert(file.clone());
        let on_change = move |this: &Rc<Self>, _: &FsEvent| {
            if this.closed.get() {
                return;
            }
            match sync::stat_opt(&this.root) {
                Err(e) => tick::uncaught(&e),
                Ok(None) => {
                    this.emit("rename", &this.root);
                    this.forget(&this.root);
                }
                Ok(Some(_)) => {
                    this.events.change.emit(&FsEvent { event_type: "change", filename: path::basename(&this.root) });
                }
            }
        };
        self.watch(&file, on_change).map(drop)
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
