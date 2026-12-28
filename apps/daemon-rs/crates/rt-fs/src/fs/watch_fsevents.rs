//! What libuv does on macOS: FSEvents for directories, with everything below when asked, and kqueue for single files.
//! Unlike libuv, which hears only what happens once its stream runs, some time after `fs.watch` returned, and nothing
//! while the stream is made anew for another directory: here every change made after `watch` returned is told.
use super::super::sys;
use super::{Events, FsEvent, watch_error};
use rt_core::Result;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{CStr, CString, OsStr, c_char, c_int, c_void};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::ptr::{null, null_mut};
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

// --- CoreFoundation and CoreServices -------------------------------------------------------------

type Ref = *mut c_void;
type StreamCallback = unsafe extern "C" fn(Ref, *mut c_void, usize, *mut c_void, *const u32, *const u64);
#[repr(C)]
struct StreamContext {
    version: isize,
    info: *mut c_void,
    retain: *const c_void,
    release: *const c_void,
    copy_description: *const c_void,
}
#[repr(C)]
struct SourceContext {
    version: isize,
    info: *mut c_void,
    retain: *const c_void,
    release: *const c_void,
    copy_description: *const c_void,
    equal: *const c_void,
    hash: *const c_void,
    schedule: *const c_void,
    cancel: *const c_void,
    perform: unsafe extern "C" fn(*mut c_void),
}
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopDefaultMode: Ref;
    static kCFTypeArrayCallBacks: c_void;
    fn CFArrayCreate(allocator: Ref, values: *const Ref, count: isize, callbacks: *const c_void) -> Ref;
    fn CFRelease(it: Ref);
    fn CFRunLoopAddSource(run_loop: Ref, source: Ref, mode: Ref);
    fn CFRunLoopGetCurrent() -> Ref;
    fn CFRunLoopRemoveSource(run_loop: Ref, source: Ref, mode: Ref);
    fn CFRunLoopRun();
    fn CFRunLoopSourceCreate(allocator: Ref, order: isize, context: *const SourceContext) -> Ref;
    fn CFRunLoopSourceSignal(source: Ref);
    fn CFRunLoopStop(run_loop: Ref);
    fn CFRunLoopWakeUp(run_loop: Ref);
    fn CFStringCreateWithFileSystemRepresentation(allocator: Ref, path: *const c_char) -> Ref;
}
#[link(name = "CoreServices", kind = "framework")]
unsafe extern "C" {
    fn FSEventStreamCreate(
        allocator: Ref,
        callback: StreamCallback,
        context: *const StreamContext,
        paths: Ref,
        since: u64,
        latency: f64,
        flags: u32,
    ) -> Ref;
    fn FSEventStreamFlushSync(stream: Ref);
    fn FSEventStreamInvalidate(stream: Ref);
    fn FSEventStreamRelease(stream: Ref);
    fn FSEventStreamScheduleWithRunLoop(stream: Ref, run_loop: Ref, mode: Ref);
    fn FSEventStreamStart(stream: Ref) -> u8;
    fn FSEventStreamStop(stream: Ref);
    fn FSEventsGetCurrentEventId() -> u64;
}
/// A burst is told after the latency instead of when it ends.
const NO_DEFER: u32 = 0x2;
/// All that happened before the stream was made is told.
const HISTORY_DONE: u32 = 0x10;
/// Files, not only the directories they are in.
const FILE_EVENTS: u32 = 0x10;
/// Dropped events, wrapped ids, the end of history, a changed root, mounts.
const SYSTEM: u32 = 0x2 | 0x4 | 0x8 | 0x10 | 0x20 | 0x40 | 0x80;
/// Created, removed, renamed.
const RENAMED: u32 = 0x100 | 0x200 | 0x800;
/// Its inode, contents, Finder info, owner or attributes.
const MODIFIED: u32 = 0x400 | 0x1000 | 0x2000 | 0x4000 | 0x8000;
const IS_DIR: u32 = 0x20000;

// --- directories ---------------------------------------------------------------------------------

struct Watched {
    id: u64,
    realpath: CString,
    recursive: bool,
    /// The last event that is not for it: the newest there was when the watch began, or when the stream before this one ended.
    since: u64,
    /// A stream was made for it.
    streamed: bool,
}
impl Watched {
    /// What a watcher of this directory hears of an event at `path`.
    fn hears(&self, path: &[u8], mut flags: u32) -> Option<FsEvent> {
        if flags & SYSTEM != 0 {
            return None;
        }
        let root = self.realpath.as_bytes();
        let mut name = path;
        if root != b"/" {
            let below = path.strip_prefix(root)?;
            name = match below {
                // The directory itself. That it was made or went seems always to be set and means nothing.
                [] => {
                    flags &= !RENAMED;
                    path.rsplit(|b| *b == b'/').next().unwrap_or_default()
                }
                [b'/', name @ ..] => name,
                _ => return None,
            };
        }
        if !self.recursive && name.iter().skip(1).any(|b| *b == b'/') {
            return None;
        }
        let changed = flags & RENAMED == 0 && (flags & MODIFIED != 0 || flags & IS_DIR == 0);
        Some(FsEvent { event_type: if changed { "change" } else { "rename" }, filename: String::from_utf8_lossy(name).into_owned() })
    }
}
enum Told {
    Events(Vec<FsEvent>),
    Failed(i32),
}
/// What the event loop and the run loop's thread share.
struct Shared {
    wanted: Mutex<Wanted>,
    tell: UnboundedSender<(u64, Told)>,
}
#[derive(Default)]
struct Wanted {
    directories: Vec<Watched>,
    /// The stream is not of these directories.
    stale: bool,
    over: bool,
}
impl Shared {
    fn wanted(&self) -> MutexGuard<'_, Wanted> {
        self.wanted.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
/// The thread's own part. One stream is for all directories: it is made anew when they change.
struct Runner {
    shared: Arc<Shared>,
    run_loop: Ref,
    stream: Cell<Ref>,
    /// The stream has told what happened before it was made.
    caught_up: Cell<bool>,
}
impl Runner {
    // SAFETY, for this impl: it lives on the stack of the thread that runs its run loop, and every callback comes from
    // that run loop, so on that thread and while it lives.

    unsafe extern "C" fn on_signal(info: *mut c_void) {
        let this = unsafe { &*info.cast::<Self>() };
        let mut wanted = this.shared.wanted();
        if wanted.over {
            unsafe { CFRunLoopStop(this.run_loop) };
        } else if wanted.stale {
            // `stop` calls `on_events`.
            drop(wanted);
            let told = this.stop();
            let mut wanted = this.shared.wanted();
            wanted.stale = false;
            for d in &mut wanted.directories {
                if std::mem::replace(&mut d.streamed, true) {
                    d.since = told.unwrap_or(d.since);
                }
            }
            let since = wanted.directories.iter().map(|d| d.since).min().unwrap_or_default();
            let paths = wanted.directories.iter().map(|d| d.realpath.clone()).collect::<Vec<_>>();
            drop(wanted);
            if let Err(errno) = this.start(&paths, since) {
                for d in &this.shared.wanted().directories {
                    let _ = this.shared.tell.send((d.id, Told::Failed(errno)));
                }
            }
        }
    }
    unsafe extern "C" fn on_events(_: Ref, info: *mut c_void, n: usize, paths: *mut c_void, flags: *const u32, ids: *const u64) {
        let (this, paths) = unsafe { (&*info.cast::<Self>(), paths.cast::<*const c_char>()) };
        let all: Vec<_> = (0..n).map(|i| unsafe { (CStr::from_ptr(*paths.add(i)).to_bytes(), *flags.add(i), *ids.add(i)) }).collect();
        if all.iter().any(|(_, flags, _)| flags & HISTORY_DONE != 0) {
            this.caught_up.set(true);
        }
        for d in &this.shared.wanted().directories {
            let new = all.iter().filter(|(.., id)| *id > d.since);
            let heard: Vec<_> = new.filter_map(|(path, flags, _)| d.hears(path, *flags)).collect();
            if !heard.is_empty() {
                let _ = this.shared.tell.send((d.id, Told::Events(heard)));
            }
        }
    }
    /// Ends the stream, if there is one. The event up to which it has told everything; None: it was still at what
    /// happened before it was made, and the next one has to begin where it did.
    fn stop(&self) -> Option<u64> {
        let stream = self.stream.replace(null_mut());
        if stream.is_null() {
            return None;
        }
        unsafe {
            let newest = FSEventsGetCurrentEventId();
            // Calls `on_events` with what still waits for the latency.
            FSEventStreamFlushSync(stream);
            FSEventStreamStop(stream);
            FSEventStreamInvalidate(stream);
            FSEventStreamRelease(stream);
            self.caught_up.get().then_some(newest)
        }
    }
    fn start(&self, paths: &[CString], since: u64) -> Result<(), i32> {
        if paths.is_empty() {
            return Ok(());
        }
        unsafe {
            let strings: Vec<Ref> = paths.iter().map(|p| CFStringCreateWithFileSystemRepresentation(null_mut(), p.as_ptr())).collect();
            let made = strings.iter().all(|s| !s.is_null());
            let array = if made { CFArrayCreate(null_mut(), strings.as_ptr(), strings.len() as isize, &raw const kCFTypeArrayCallBacks) } else { null_mut() };
            strings.into_iter().filter(|s| !s.is_null()).for_each(|s| CFRelease(s));
            if array.is_null() {
                return Err(libc::ENOMEM);
            }
            let info = (&raw const *self).cast_mut().cast();
            let context = StreamContext { version: 0, info, retain: null(), release: null(), copy_description: null() };
            let stream = FSEventStreamCreate(null_mut(), Self::on_events, &context, array, since, 0.05, NO_DEFER | FILE_EVENTS);
            CFRelease(array);
            if stream.is_null() {
                return Err(libc::ENOMEM);
            }
            self.caught_up.set(false);
            FSEventStreamScheduleWithRunLoop(stream, self.run_loop, kCFRunLoopDefaultMode);
            if FSEventStreamStart(stream) == 0 {
                FSEventStreamInvalidate(stream);
                FSEventStreamRelease(stream);
                return Err(libc::EMFILE);
            }
            self.stream.set(stream);
        }
        Ok(())
    }
    /// The thread's body. Tells its run loop and the source that wakes it.
    fn run(shared: Arc<Shared>, ready: &mpsc::Sender<RunLoop>) {
        unsafe {
            let this = Self { shared, run_loop: CFRunLoopGetCurrent(), stream: Cell::new(null_mut()), caught_up: Cell::new(false) };
            let context = SourceContext {
                version: 0,
                info: (&raw const this).cast_mut().cast(),
                retain: null(),
                release: null(),
                copy_description: null(),
                equal: null(),
                hash: null(),
                schedule: null(),
                cancel: null(),
                perform: Self::on_signal,
            };
            let source = CFRunLoopSourceCreate(null_mut(), 0, &context);
            if source.is_null() {
                return;
            }
            CFRunLoopAddSource(this.run_loop, source, kCFRunLoopDefaultMode);
            let _ = ready.send(RunLoop { run_loop: this.run_loop, source });
            CFRunLoopRun();
            this.stop();
            CFRunLoopRemoveSource(this.run_loop, source, kCFRunLoopDefaultMode);
        }
    }
}
struct RunLoop {
    run_loop: Ref,
    source: Ref,
}
// SAFETY: signalling a source and waking a run loop is allowed from any thread.
unsafe impl Send for RunLoop {}

/// The run loop's thread, as the event loop sees it.
struct Directories {
    shared: Arc<Shared>,
    run_loop: RunLoop,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Directories {
    fn new(tell: UnboundedSender<(u64, Told)>) -> Result<Self, i32> {
        let shared = Arc::new(Shared { wanted: Mutex::default(), tell });
        let (ready, started) = mpsc::channel();
        let theirs = shared.clone();
        let thread = std::thread::Builder::new().name("fsevents".into()).spawn(move || Runner::run(theirs, &ready));
        let thread = thread.map_err(|e| e.raw_os_error().unwrap_or(libc::EAGAIN))?;
        let run_loop = started.recv().map_err(|_| libc::ENOMEM)?;
        Ok(Self { shared, run_loop, thread: Some(thread) })
    }
    fn change(&self, how: impl FnOnce(&mut Wanted)) {
        // Held to the end: the thread reads it before it stops, so the run loop is there to be woken.
        let mut wanted = self.shared.wanted();
        how(&mut wanted);
        // SAFETY: both live until the thread is joined.
        unsafe {
            CFRunLoopSourceSignal(self.run_loop.source);
            CFRunLoopWakeUp(self.run_loop.run_loop);
        }
    }
}
impl Drop for Directories {
    fn drop(&mut self) {
        self.change(|w| w.over = true);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        // SAFETY: made by the thread, which is done with it.
        unsafe { CFRelease(self.run_loop.source) };
    }
}

// --- the event loop's side -----------------------------------------------------------------------

/// The watches of this thread's event loop.
struct Hub {
    /// A kqueue, for files.
    files: AsyncFd<OwnedFd>,
    tell: UnboundedSender<(u64, Told)>,
    directories: RefCell<Option<Directories>>,
    watches: RefCell<HashMap<u64, Weak<Native>>>,
    last_id: Cell<u64>,
}
thread_local!(static HUB: RefCell<Option<Rc<Hub>>> = const { RefCell::new(None) });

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
        let kqueue = unsafe {
            let fd = libc::kqueue();
            if fd < 0 {
                return Err(crate::errors::last_errno());
            }
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            OwnedFd::from_raw_fd(fd)
        };
        // A kqueue can be waited on for reading only.
        // SAFETY: an OwnedFd is the same open descriptor for as long as it lives.
        let files = unsafe { AsyncFd::register_with_interest(kqueue, Interest::READABLE) };
        let files = files.map_err(|e| std::io::Error::from(e).raw_os_error().unwrap_or(libc::EIO))?;
        let (tell, told) = unbounded_channel();
        let hub = Rc::new(Self { files, tell, directories: RefCell::default(), watches: RefCell::default(), last_id: Cell::new(0) });
        HUB.set(Some(hub.clone()));
        tokio::task::spawn_local(Self::run(hub.clone(), told, Running));
        Ok(hub)
    }
    async fn run(self: Rc<Self>, mut told: UnboundedReceiver<(u64, Told)>, _running: Running) {
        loop {
            tokio::select! {
                changed = self.changed_files() => {
                    let Some(changed) = changed else { return };
                    for (id, notes) in changed {
                        if let Some(native) = self.watch(id) {
                            native.on_file(&self, notes);
                        }
                    }
                }
                Some((id, told)) = told.recv() => {
                    if let Some(native) = self.watch(id) {
                        native.on_directory(told);
                    }
                }
            }
            // Whatever the listeners queued runs between batches, as between two turns of Node's loop.
            tokio::task::yield_now().await;
        }
    }
    fn watch(&self, id: u64) -> Option<Rc<Native>> {
        self.watches.borrow().get(&id)?.upgrade()
    }
    /// Waits for files something happened to: the id of each watch and the `NOTE_` bits.
    async fn changed_files(&self) -> Option<Vec<(u64, u32)>> {
        loop {
            let mut ready = self.files.readable().await.ok()?;
            let read = ready.try_io(|kqueue| {
                // SAFETY: the array is passed with its own length; a kevent is plain data.
                unsafe {
                    let mut events: [libc::kevent; 64] = std::mem::zeroed();
                    let now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
                    match libc::kevent(kqueue.as_raw_fd(), null(), 0, events.as_mut_ptr(), events.len() as c_int, &now) {
                        -1 => Err(std::io::Error::last_os_error()),
                        0 => Err(std::io::ErrorKind::WouldBlock.into()),
                        n => Ok(events[..n as usize].iter().map(|e| (e.udata as u64, e.fflags)).collect()),
                    }
                }
            });
            match read {
                Ok(Ok(changed)) => return Some(changed),
                Ok(Err(e)) if e.raw_os_error() == Some(libc::EINTR) => {}
                Ok(Err(_)) => return None,
                Err(_would_block) => {}
            }
        }
    }
    /// Asks for the next thing that happens to the file, and only that one.
    fn arm(&self, fd: RawFd, id: u64) -> Result<(), i32> {
        let change = libc::kevent {
            ident: fd as usize,
            filter: libc::EVFILT_VNODE,
            flags: libc::EV_ADD | libc::EV_ONESHOT,
            fflags: libc::NOTE_ATTRIB | libc::NOTE_WRITE | libc::NOTE_RENAME | libc::NOTE_DELETE | libc::NOTE_EXTEND | libc::NOTE_REVOKE,
            data: 0,
            udata: id as *mut c_void,
        };
        // SAFETY: one change, no room for events.
        match unsafe { libc::kevent(self.files.get_ref().as_raw_fd(), &change, 1, null_mut(), 0, null()) } {
            0 => Ok(()),
            _ => Err(crate::errors::last_errno()),
        }
    }
}

/// One `FSEvent` handle.
pub(super) struct Native {
    hub: Weak<Hub>,
    id: u64,
    /// The file, open; a directory needs none.
    file: RefCell<Option<OwnedFd>>,
    pub(super) closed: Cell<bool>,
    events: Rc<Events>,
}
impl Native {
    pub(super) fn start(path: &str, recursive: bool, events: Rc<Events>) -> Result<Rc<Self>> {
        let watched = || -> Result<Rc<Self>, i32> {
            let name = OsStr::new(path);
            // SAFETY: a new descriptor, owned here alone.
            let file = unsafe { OwnedFd::from_raw_fd(sys::open(name, libc::O_RDONLY, 0)?) };
            let is_directory = sys::fstat(file.as_raw_fd()).is_ok_and(|s| s.is_directory());
            let hub = Hub::get()?;
            let id = hub.last_id.get() + 1;
            hub.last_id.set(id);
            let file = if is_directory {
                drop(file);
                let realpath = CString::new(sys::realpath(name)?.as_bytes()).map_err(|_| libc::EINVAL)?;
                let mut directories = hub.directories.borrow_mut();
                let directories = match &mut *directories {
                    Some(d) => d,
                    none => none.insert(Directories::new(hub.tell.clone())?),
                };
                // SAFETY: takes nothing.
                let since = unsafe { FSEventsGetCurrentEventId() };
                directories.change(|w| {
                    w.directories.push(Watched { id, realpath, recursive, since, streamed: false });
                    w.stale = true;
                });
                None
            } else {
                hub.arm(file.as_raw_fd(), id)?;
                Some(file)
            };
            let native = Rc::new(Self { hub: Rc::downgrade(&hub), id, file: RefCell::new(file), closed: Cell::new(false), events });
            hub.watches.borrow_mut().insert(id, Rc::downgrade(&native));
            Ok(native)
        };
        watched().map_err(|errno| watch_error(errno, Some(path)))
    }
    fn on_directory(&self, told: Told) {
        match told {
            Told::Events(all) => {
                for event in all {
                    if !self.closed.get() {
                        self.events.change.emit(&event);
                    }
                }
            }
            Told::Failed(errno) => {
                self.close();
                self.events.failed(&watch_error(errno, None));
            }
        }
    }
    fn on_file(&self, hub: &Hub, notes: u32) {
        let Some(fd) = self.file.borrow().as_ref().map(AsRawFd::as_raw_fd) else { return };
        let event_type = if notes & (libc::NOTE_ATTRIB | libc::NOTE_EXTEND) != 0 { "change" } else { "rename" };
        let mut path = [0 as c_char; libc::PATH_MAX as usize];
        // Its name now; for a deleted file the last one it had.
        // SAFETY: room for the longest path; what is there ends in a NUL.
        let name = unsafe {
            libc::fcntl(fd, libc::F_GETPATH, path.as_mut_ptr());
            CStr::from_ptr(path.as_ptr()).to_bytes()
        };
        let name = name.rsplit(|b| *b == b'/').next().unwrap_or_default();
        self.events.change.emit(&FsEvent { event_type, filename: String::from_utf8_lossy(name).into_owned() });
        if !self.closed.get() {
            let _ = hub.arm(fd, self.id);
        }
    }
    pub(super) fn close(&self) {
        if self.closed.replace(true) {
            return;
        }
        // Closing the file takes its watch off.
        let is_directory = self.file.take().is_none();
        let Some(hub) = self.hub.upgrade() else { return };
        hub.watches.borrow_mut().remove(&self.id);
        if is_directory && let Some(directories) = &*hub.directories.borrow() {
            directories.change(|w| {
                w.directories.retain(|d| d.id != self.id);
                w.stale = true;
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_event_is_told_as_libuv_does() {
        let (created, modified, removed) = (0x100 | 0x10000, 0x1000 | 0x10000, 0x200 | 0x10000);
        for (root, recursive, path, flags, want) in [
            ("/a/b", false, "/a/b/c", created, Some(("rename", "c"))),
            ("/a/b", false, "/a/b/c", modified, Some(("change", "c"))),
            ("/a/b", false, "/a/b/c", created | modified, Some(("rename", "c"))),
            ("/a/b", false, "/a/b/c", removed, Some(("rename", "c"))),
            ("/a/b", false, "/a/b/c/d", created, None),
            ("/a/b", true, "/a/b/c/d", created, Some(("rename", "c/d"))),
            ("/a/b", true, "/a/bc", created, None),
            ("/a/b", true, "/a", created, None),
            ("/a/b", true, "/a/b", created | IS_DIR, Some(("rename", "b"))),
            ("/a/b", true, "/a/b", 0x100 | 0x400 | IS_DIR, Some(("change", "b"))),
            ("/a/b", true, "/a/b/c", 0x40, None),
            ("/", true, "/a/b", created, Some(("rename", "/a/b"))),
        ] {
            let watched = Watched { id: 1, realpath: CString::new(root).unwrap(), recursive, since: 0, streamed: true };
            let got = watched.hears(path.as_bytes(), flags);
            assert_eq!(got.as_ref().map(|e| (e.event_type, e.filename.as_str())), want, "{root} {path} {flags:x}");
        }
    }
}
