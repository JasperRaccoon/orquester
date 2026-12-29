//! Port of apps/daemon/src/desktops/voxl-streams.ts
//!
//! The voxl process of each running `voxl` desktop.
//!
//! voxl costs CPU whenever the screen changes, viewers or not, so it runs only while someone watches: the first relay viewer starts it (as
//! the `voxl` window of the desktop's tmux service session, torn down with the desktop), the last one leaving stops it after a grace period (a
//! reconnect within it is instant). Readiness is voxl's listen line in its log (watched, never polled) confirmed by one `/healthz`; its exit
//! lands in `voxl.exit`, also watched. A voxl that fails to start or exits on its own never touches the desktop: its stream turns
//! `unavailable` (viewers use RFB) with the reason, and turns `ready` again after a cooldown (30 s) so the next viewer may try again. A crash
//! loop is cut short: after 3 failures within 5 minutes it stays `unavailable` until asked again (PATCH `video: voxl` probes again at once) or
//! the desktop restarts.
//!
//! The summary's state: `ready` = viewers may connect (whether or not voxl runs right now), `unavailable` = use RFB. After a daemon restart a
//! voxl still running is adopted (port and password are in its env file), else whatever is left of it is stopped.
//!
//! Keymap: voxl reads the X keymap once, at its start, and binds keysyms it lacks onto spare keycodes from its own list; the automation engine
//! re-reads the keymap on every MappingNotify and prefers spare keycodes outside voxl's list (engine.rs), so neither overwrites the other's
//! bindings. One voxl per desktop at most (a second would wipe the first one's scratch bindings).
use super::desktop_host::{DesktopGroupOwner, DesktopHost, DesktopRmOptions, DesktopVoxlOptions, DesktopWatch, wait_for};
use super::host_env::DesktopLayout;
use super::manager::NewServiceWindowOptions;
use super::voxl::{
    VOXL_WINDOW, VoxlEnvOptions, new_voxl_password, parse_voxl_env_file, voxl_args, voxl_bind_failed, voxl_env_file_content, voxl_failure_line,
    voxl_files, voxl_healthz, voxl_listening,
};
use futures::future::{Either, select};
use indexmap::IndexMap;
use orq_api_5::api_pkg::{DesktopVoxlStream, DesktopVoxlStreamState};
use rt::console::Logger;
use rt::env::Env;
use rt::process::{SIGKILL, SIGTERM};
use rt::promise::after_microtasks;
use rt::stream::Duplex;
use rt::time::{Timer, now_ms, set_timeout};
use rt::{Deferred, Error, ErrorClass, LocalBoxFuture, Promise, Result};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

/// What the streams need of a running desktop.
#[derive(Clone)]
pub struct VoxlDesktop {
    pub id: String,
    pub machine: Rc<dyn DesktopHost>,
    pub layout: DesktopLayout,
    pub display: i64,
    /// Its tmux service session.
    pub session: String,
}

/// One viewer's hold on a running voxl: how the relay reaches it. Call `release` once the viewer left (idempotent; dropping the lease does not
/// release it).
#[derive(Clone)]
pub struct VoxlLease {
    pub port: u16,
    pub password: String,
    pub connect: Rc<dyn Fn() -> LocalBoxFuture<'static, Result<Duplex>>>,
    pub release: Rc<dyn Fn()>,
}

/// Gets a viewer its [`VoxlLease`] (started for it, or shared); fails with a [`VoxlUnavailableError`].
pub type AcquireVoxl = Rc<dyn Fn() -> LocalBoxFuture<'static, Result<VoxlLease>>>;

/// Why a viewer cannot have voxl (the relay closes with it).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoxlUnavailableError {
    pub message: String,
}
impl VoxlUnavailableError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into() }
    }
}
impl ErrorClass for VoxlUnavailableError {
    fn name(&self) -> Cow<'static, str> {
        "VoxlUnavailableError".into()
    }
    fn message(&self) -> String {
        self.message.clone()
    }
}

struct VoxlProcess {
    port: u16,
    password: String,
    exit_watch: RefCell<Option<Rc<dyn DesktopWatch>>>,
    /// Its stop was asked for: its exit is no news.
    stopping: Cell<bool>,
}
impl VoxlProcess {
    fn new(port: u16, password: String) -> Rc<Self> {
        Rc::new(Self { port, password, exit_watch: RefCell::default(), stopping: Cell::new(false) })
    }
    /// Its exit is not followed any more.
    fn unwatch(&self) {
        let watch = self.exit_watch.take();
        if let Some(watch) = watch {
            watch.close();
        }
    }
}

/// One desktop's stream, shared as `Rc` (TS compares it by identity).
struct Entry {
    desktop: VoxlDesktop,
    state: RefCell<DesktopVoxlStream>,
    binary: RefCell<Option<String>>,
    proc: RefCell<Option<Rc<VoxlProcess>>>,
    starting: RefCell<Option<Promise<Result<Rc<VoxlProcess>>>>>,
    /// The check for the machine's voxl while the state is `starting` (a viewer waits for it).
    probing: RefCell<Option<Promise<()>>>,
    /// The check for a voxl left from before a daemon restart failed: one may still run.
    left_unchecked: Cell<bool>,
    viewers: Cell<i64>,
    idle_timer: RefCell<Option<Timer>>,
    /// Turns an `unavailable` stream back to `ready` after a failure.
    retry_timer: RefCell<Option<Timer>>,
    /// When voxl failed to start or exited on its own, within the last [`FAILURE_WINDOW_MS`].
    failures: RefCell<Vec<i64>>,
    /// Bumped when the desktop goes or switches away: work of an older attach is dropped.
    epoch: Cell<i64>,
}

impl Entry {
    fn clear_idle_timer(&self) {
        if let Some(timer) = self.idle_timer.take() {
            timer.clear();
        }
    }
    fn clear_retry_timer(&self) {
        if let Some(timer) = self.retry_timer.take() {
            timer.clear();
        }
    }
    fn set_state(&self, state: DesktopVoxlStreamState, reason: Option<String>) {
        *self.state.borrow_mut() = DesktopVoxlStream { state, reason };
    }
    fn is(&self, state: DesktopVoxlStreamState) -> bool {
        self.state.borrow().state == state
    }
}

/// [`DesktopVoxlStreams::new`]'s options. No callback runs while the streams hold a borrow.
#[derive(Clone)]
pub struct DesktopVoxlStreamsOptions {
    /// A desktop's stream state changed (the manager emits `updated`).
    pub changed: Rc<dyn Fn(&str)>,
    /// Its `warn`.
    pub logger: Rc<dyn Logger>,
    /// How long voxl has to print its listen line (default 15 s).
    pub ready_timeout_ms: Option<i64>,
    /// SIGTERM → SIGKILL grace when stopping it (default 5 s).
    pub stop_grace_ms: Option<i64>,
    /// How long voxl keeps running after its last viewer left (default 30 s).
    pub idle_stop_ms: Option<i64>,
}

/// Options of [`DesktopVoxlStreams::attach`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VoxlAttachOptions {
    /// Daemon restart: a voxl still running from before is taken over, anything else left of one is stopped.
    pub adopt: bool,
}

/// Options of [`DesktopVoxlStreams::detach`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VoxlDetachOptions {
    /// Stop a running voxl too (a switch); a teardown leaves that to the session's end.
    pub kill: bool,
}

const READY_TIMEOUT_MS: i64 = 15_000;
const STOP_GRACE_MS: i64 = 5_000;
const IDLE_STOP_MS: i64 = 30_000;
/// How long a stream stays `unavailable` after voxl failed before the next viewer may try again.
const RETRY_AFTER_MS: i64 = 30_000;
/// How long a viewer waits for voxl in all (its check, its start). The relay adds at most its 10 s upstream handshake (ws_routes.rs); together
/// they stay below the browser client's 45 s wait for voxl's `hello` (packages/ui …/stream/voxl/connection.ts), so the relay answers first.
const ACQUIRE_TIMEOUT_MS: i64 = 30_000;
/// This many voxl failures within [`FAILURE_WINDOW_MS`] stop the automatic retries.
const MAX_FAILURES: usize = 3;
const FAILURE_WINDOW_MS: i64 = 5 * 60_000;
const HEALTHZ_TIMEOUT_MS: i64 = 5_000;
const LOG_TAIL_BYTES: i64 = 16 * 1024;

/// The voxl streams of the running desktops. It keeps a `Weak` to itself for its timers and watches, so its methods take `&self`; what they
/// start runs on even when the returned promise is dropped.
pub struct DesktopVoxlStreams {
    options: DesktopVoxlStreamsOptions,
    this: Weak<DesktopVoxlStreams>,
    entries: RefCell<IndexMap<String, Rc<Entry>>>,
    ready_timeout_ms: i64,
    stop_grace_ms: i64,
    idle_stop_ms: i64,
}
impl DesktopVoxlStreams {
    /// Streams that follow no desktop yet.
    pub fn new(options: DesktopVoxlStreamsOptions) -> Rc<Self> {
        Rc::new_cyclic(|this| Self {
            this: this.clone(),
            entries: RefCell::default(),
            ready_timeout_ms: options.ready_timeout_ms.unwrap_or(READY_TIMEOUT_MS),
            stop_grace_ms: options.stop_grace_ms.unwrap_or(STOP_GRACE_MS),
            idle_stop_ms: options.idle_stop_ms.unwrap_or(IDLE_STOP_MS),
            options,
        })
    }

    /// The stream state of a desktop the streams follow, else `None`.
    pub fn state(&self, desktop_id: &str) -> Option<DesktopVoxlStream> {
        let entries = self.entries.borrow();
        entries.get(desktop_id).map(|entry| entry.state.borrow().clone())
    }

    /// A desktop now runs with `video: voxl`: find its machine's voxl (state `ready`, or `unavailable` with the reason). `changed` is called
    /// before this returns (state `starting`). Never fails.
    pub fn attach(&self, desktop: VoxlDesktop, options: VoxlAttachOptions) -> Promise<()> {
        self.drop_entry(&desktop.id);
        let entry = Rc::new(Entry {
            desktop,
            state: RefCell::new(DesktopVoxlStream { state: DesktopVoxlStreamState::Starting, reason: None }),
            binary: RefCell::default(),
            proc: RefCell::default(),
            starting: RefCell::default(),
            probing: RefCell::default(),
            left_unchecked: Cell::new(false),
            viewers: Cell::new(0),
            idle_timer: RefCell::default(),
            retry_timer: RefCell::default(),
            failures: RefCell::default(),
            epoch: Cell::new(0),
        });
        self.entries.borrow_mut().insert(entry.desktop.id.clone(), entry.clone());
        (self.options.changed)(&entry.desktop.id);
        let (this, probed) = (self.this(), entry.clone());
        // It waits at least once: `probing` is set before it clears it.
        let probing = rt::spawn(async move { this.probe(&probed, options).await });
        *entry.probing.borrow_mut() = Some(probing.clone());
        probing
    }

    /// The desktop stops streaming with voxl (switched to RFB, stopped, gone); it is forgotten before this returns. Its viewers' relays close.
    /// `kill` also stops a voxl that an unfinished or failed check has not adopted.
    pub fn detach(&self, desktop_id: &str, options: VoxlDetachOptions) -> Promise<Result<()>> {
        let Some(entry) = self.entry(desktop_id) else { return Promise::resolved(Ok(())) };
        self.drop_entry(desktop_id);
        if !options.kill {
            return Promise::resolved(Ok(()));
        }
        let this = self.this();
        rt::spawn(async move {
            let (running, starting) = (entry.proc.borrow().clone(), entry.starting.borrow().clone());
            let proc = match (running, starting) {
                (Some(proc), _) => Some(proc),
                (None, Some(starting)) => starting.await.ok(),
                (None, None) => None,
            };
            let maybe_running =
                proc.is_some() || entry.starting.borrow().is_some() || entry.probing.borrow().is_some() || entry.left_unchecked.get();
            if maybe_running {
                this.stop_process(&entry.desktop, proc.as_ref()).await?;
            }
            Ok(())
        })
    }

    /// A viewer wants voxl: the running one, or a new one started for it (concurrent viewers share one start); while the machine's voxl is
    /// still being looked for, it waits for that. Fails with a [`VoxlUnavailableError`] when voxl cannot run (the state says why), or when it
    /// is not ready within the acquire budget (a start still under way goes on for the next viewer).
    pub fn acquire(&self, desktop_id: &str) -> Promise<Result<VoxlLease>> {
        let (this, desktop_id) = (self.this(), desktop_id.to_owned());
        let expiry = Deferred::new();
        let expired = expiry.promise();
        let timer = set_timeout(ACQUIRE_TIMEOUT_MS, move || _ = expiry.resolve(())).unref();
        rt::spawn(async move {
            let lease = this.lease(&desktop_id, expired).await;
            timer.clear();
            lease
        })
    }

    /// Daemon shutdown: timers and watches only; a running voxl keeps running (the next boot adopts or stops it).
    pub fn shutdown(&self) {
        let ids: Vec<String> = self.entries.borrow().keys().cloned().collect();
        for id in &ids {
            self.drop_entry(id);
        }
    }

    fn this(&self) -> Rc<Self> {
        self.this.upgrade().expect("the streams live in an Rc")
    }
    fn entry(&self, desktop_id: &str) -> Option<Rc<Entry>> {
        self.entries.borrow().get(desktop_id).cloned()
    }
    fn warn(&self, line: &str) {
        self.options.logger.warn(line);
    }

    async fn lease(self: &Rc<Self>, desktop_id: &str, expired: Promise<()>) -> Result<VoxlLease> {
        let budget = format!("{} s", rt::num::round_i64(ACQUIRE_TIMEOUT_MS as f64 / 1000.0));
        let mut entry = self.entry(desktop_id);
        // While the machine's voxl is being looked for (`starting`), the viewer waits for the answer.
        while let Some(probing) = entry.as_ref().and_then(|entry| entry.probing.borrow().clone()) {
            if unless_expired(probing, &expired).await.is_none() {
                return Err(VoxlUnavailableError::new(format!("voxl was still being checked after {budget}.")).into());
            }
            entry = self.entry(desktop_id);
        }
        let Some(entry) = entry else { return Err(VoxlUnavailableError::new("This desktop does not stream with voxl.").into()) };
        if entry.is(DesktopVoxlStreamState::Unavailable) || (entry.binary.borrow().is_none() && entry.proc.borrow().is_none()) {
            let reason = entry.state.borrow().reason.clone();
            return Err(VoxlUnavailableError::new(reason.unwrap_or_else(|| "voxl is not available.".to_owned())).into());
        }
        let epoch = entry.epoch.get();
        entry.viewers.set(entry.viewers.get() + 1);
        entry.clear_idle_timer();
        let running = entry.proc.borrow().clone();
        let started = match running {
            Some(proc) => Ok(proc),
            None => match unless_expired(self.start(&entry, epoch), &expired).await {
                Some(started) => started,
                None => Err(VoxlUnavailableError::new(format!("voxl did not become ready within {budget}.")).into()),
            },
        };
        let proc = match started {
            Ok(proc) => proc,
            Err(error) => {
                self.leave(&entry, epoch);
                return Err(if error.is::<VoxlUnavailableError>() { error } else { VoxlUnavailableError::new(error.message()).into() });
            }
        };
        if !self.current(&entry, epoch) {
            return Err(VoxlUnavailableError::new("This desktop no longer streams with voxl.").into());
        }
        let (machine, port) = (entry.desktop.machine.clone(), proc.port);
        let (this, released) = (self.clone(), Cell::new(false));
        Ok(VoxlLease {
            port,
            password: proc.password.clone(),
            connect: Rc::new(move || {
                let machine = machine.clone();
                Box::pin(async move { machine.connect_tcp(port).await })
            }),
            release: Rc::new(move || {
                if !released.replace(true) {
                    this.leave(&entry, epoch);
                }
            }),
        })
    }

    fn current(&self, entry: &Rc<Entry>, epoch: i64) -> bool {
        self.entries.borrow().get(&entry.desktop.id).is_some_and(|other| Rc::ptr_eq(other, entry)) && entry.epoch.get() == epoch
    }

    /// Look for the machine's voxl (a VM's first one is copied over the box link), then settle the state.
    async fn probe(self: &Rc<Self>, entry: &Rc<Entry>, options: VoxlAttachOptions) {
        let desktop = &entry.desktop;
        let epoch = entry.epoch.get();
        let mut reason = None;
        let status = desktop.machine.voxl(DesktopVoxlOptions::default()).await;
        // JS never goes on in the turn of the call.
        after_microtasks(1).await;
        match status {
            Ok(status) => match status.path.filter(|path| status.available && !path.is_empty()) {
                Some(path) => *entry.binary.borrow_mut() = Some(path),
                None => reason = Some(status.reason.unwrap_or_else(|| "voxl is not available.".to_owned())),
            },
            Err(error) => reason = Some(format!("voxl could not be checked: {}", error.message())),
        }
        if !self.current(entry, epoch) {
            return;
        }
        if options.adopt
            && let Err(error) = self.adopt_or_clean(entry).await
        {
            entry.left_unchecked.set(true);
            self.warn(&format!("Desktop {}: voxl reattach failed {error:?}", desktop.id));
        }
        if !self.current(entry, epoch) {
            return;
        }
        entry.probing.take();
        let ready = entry.binary.borrow().is_some() || entry.proc.borrow().is_some();
        if ready {
            entry.set_state(DesktopVoxlStreamState::Ready, None);
        } else {
            entry.set_state(DesktopVoxlStreamState::Unavailable, Some(reason.unwrap_or_else(|| "voxl is not available.".to_owned())));
        }
        (self.options.changed)(&desktop.id);
    }

    fn drop_entry(&self, desktop_id: &str) {
        let Some(entry) = self.entry(desktop_id) else { return };
        entry.epoch.set(entry.epoch.get() + 1);
        entry.clear_idle_timer();
        entry.clear_retry_timer();
        let proc = entry.proc.borrow().clone();
        if let Some(proc) = proc {
            proc.unwatch();
        }
        self.entries.borrow_mut().shift_remove(desktop_id);
    }

    /// A viewer left: the last one arms the idle stop.
    fn leave(self: &Rc<Self>, entry: &Rc<Entry>, epoch: i64) {
        if !self.current(entry, epoch) {
            return;
        }
        entry.viewers.set((entry.viewers.get() - 1).max(0));
        if entry.viewers.get() > 0 || entry.idle_timer.borrow().is_some() {
            return;
        }
        let (this, idle) = (self.clone(), entry.clone());
        let timer = set_timeout(self.idle_stop_ms, move || {
            idle.idle_timer.take();
            if !this.current(&idle, epoch) || idle.viewers.get() > 0 {
                return;
            }
            let Some(proc) = idle.proc.take() else { return };
            proc.stopping.set(true);
            proc.unwatch();
            rt::spawn(async move {
                if let Err(error) = this.stop_process(&idle.desktop, Some(&proc)).await {
                    this.warn(&format!("Desktop {}: stopping voxl failed {error:?}", idle.desktop.id));
                }
            })
            .detach();
        });
        *entry.idle_timer.borrow_mut() = Some(timer.unref());
    }

    /// The start under way, or a new one (`entry.starting ??= startProcess()`).
    fn start(self: &Rc<Self>, entry: &Rc<Entry>, epoch: i64) -> Promise<Result<Rc<VoxlProcess>>> {
        if let Some(starting) = entry.starting.borrow().clone() {
            return starting;
        }
        let (this, started) = (self.clone(), entry.clone());
        // It waits at least once: `starting` is set before it clears it.
        let starting = rt::spawn(async move { this.start_process(&started, epoch).await });
        *entry.starting.borrow_mut() = Some(starting.clone());
        starting
    }

    /// Start voxl for `entry` (a taken port is retried once with another); the state follows the outcome.
    async fn start_process(self: &Rc<Self>, entry: &Rc<Entry>, epoch: i64) -> Result<Rc<VoxlProcess>> {
        let started = match self.launch(entry, epoch).await {
            Ok(proc) => self.launched(entry, epoch, proc).await,
            Err(error) => Err(error),
        };
        let started = started.map_err(|error| {
            let reason =
                if error.is::<VoxlUnavailableError>() { error.message().to_owned() } else { format!("voxl could not start: {}", error.message()) };
            if self.current(entry, epoch) {
                self.warn(&format!("Desktop {}: {reason}", entry.desktop.id));
                self.failed(entry, epoch, &reason);
            }
            Error::from(VoxlUnavailableError::new(reason))
        });
        if self.current(entry, epoch) {
            entry.starting.take();
        }
        started
    }

    async fn launched(self: &Rc<Self>, entry: &Rc<Entry>, epoch: i64, proc: Rc<VoxlProcess>) -> Result<Rc<VoxlProcess>> {
        let desktop = &entry.desktop;
        if !self.current(entry, epoch) {
            self.stop_process(desktop, Some(&proc)).await?;
            return Err(VoxlUnavailableError::new("This desktop no longer streams with voxl.").into());
        }
        *entry.proc.borrow_mut() = Some(proc.clone());
        self.watch_exit(entry, epoch, &proc);
        if !entry.is(DesktopVoxlStreamState::Ready) {
            entry.set_state(DesktopVoxlStreamState::Ready, None);
            (self.options.changed)(&desktop.id);
        }
        if entry.viewers.get() == 0 {
            self.leave(entry, epoch);
        }
        Ok(proc)
    }

    async fn launch(&self, entry: &Rc<Entry>, epoch: i64) -> Result<Rc<VoxlProcess>> {
        let desktop = &entry.desktop;
        let (machine, layout) = (&desktop.machine, &desktop.layout);
        let files = voxl_files(&layout.dir);
        let scripts = machine.scripts().await;
        // JS never goes on in the turn of the call.
        after_microtasks(1).await;
        let scripts = scripts?;
        // At most one voxl per display: anything left of an earlier one goes first.
        self.stop_process(desktop, None).await?;
        let mut attempt = 1;
        loop {
            if !self.current(entry, epoch) {
                return Err(VoxlUnavailableError::new("This desktop no longer streams with voxl.").into());
            }
            let port = machine.allocate_port().await?;
            let password = new_voxl_password();
            machine.rm(&files.exit, DesktopRmOptions::default()).await?;
            machine.rm(&files.log, DesktopRmOptions::default()).await?;
            // Removed first so the new file is created 0600.
            machine.rm(&files.env, DesktopRmOptions::default()).await?;
            let env = voxl_env_file_content(&VoxlEnvOptions {
                display: desktop.display,
                xauthority: layout.xauthority.clone(),
                run_dir: layout.run_dir.clone(),
                password: password.clone(),
                port,
            });
            machine.write_file(&files.env, env.as_bytes(), 0o600).await?;
            let binary = entry.binary.borrow().clone().unwrap_or_default();
            let mut args = vec![scripts.voxl.clone(), layout.dir.clone(), binary];
            args.extend(voxl_args(port));
            machine
                .tmux()
                .new_service_window(NewServiceWindowOptions {
                    session: desktop.session.clone(),
                    name: VOXL_WINDOW.to_owned(),
                    cwd: layout.dir.clone(),
                    env: Env::default(),
                    bin: "/bin/sh".to_owned(),
                    args,
                })
                .await?;
            let (looked, log, exit) = (machine.clone(), files.log.clone(), files.exit.clone());
            let settled = wait_for(
                machine,
                &layout.dir,
                Rc::new(move || {
                    let (machine, log, exit) = (looked.clone(), log.clone(), exit.clone());
                    Box::pin(async move { Ok(voxl_listening(&log_tail(&machine, &log).await, port) || machine.exists(&exit).await.unwrap_or(false)) })
                }),
                self.ready_timeout_ms,
            )
            .await;
            let exited = machine.exists(&files.exit).await.unwrap_or(false);
            if exited {
                let log = log_tail(machine, &files.log).await;
                if voxl_bind_failed(&log) && attempt == 1 {
                    attempt += 1;
                    continue;
                }
                let code = parse_int_text(machine.read_text(&files.exit).await.ok().flatten().as_deref());
                return Err(VoxlUnavailableError::new(exit_reason("voxl exited while starting", code, &voxl_failure_line(&log))).into());
            }
            if !settled {
                self.stop_process(desktop, None).await?;
                let seconds = rt::num::round_i64(self.ready_timeout_ms as f64 / 1000.0);
                return Err(VoxlUnavailableError::new(format!("voxl did not start within {seconds} s.")).into());
            }
            if !healthy(machine, port).await {
                self.stop_process(desktop, None).await?;
                return Err(VoxlUnavailableError::new("voxl started but did not answer its health check.").into());
            }
            return Ok(VoxlProcess::new(port, password));
        }
    }

    /// Follow `voxl.exit`: an exit nobody asked for makes the stream unavailable (viewers use RFB).
    fn watch_exit(self: &Rc<Self>, entry: &Rc<Entry>, epoch: i64, proc: &Rc<VoxlProcess>) {
        let handled = Rc::new(Cell::new(false));
        let check = {
            let (this, entry, proc) = (self.clone(), entry.clone(), proc.clone());
            Rc::new(move || {
                if handled.get() || proc.stopping.get() {
                    return;
                }
                let (this, entry, proc, handled) = (this.clone(), entry.clone(), proc.clone(), handled.clone());
                rt::spawn(async move { this.check_exit(&entry, epoch, &proc, &handled).await }).detach();
            })
        };
        let (on_change, this, desktop_id) = (check.clone(), self.clone(), entry.desktop.id.clone());
        let watching = entry.desktop.machine.watch(
            &entry.desktop.layout.dir,
            Rc::new(move |name| {
                if name.is_none_or(|name| name == "voxl.exit") {
                    on_change();
                }
            }),
            Rc::new(move |error| this.warn(&format!("Desktop {desktop_id}: voxl exit watch failed {error:?}"))),
        );
        match watching {
            Ok(watch) => *proc.exit_watch.borrow_mut() = Some(watch),
            Err(error) => self.warn(&format!("Desktop {}: could not watch voxl's exit {error:?}", entry.desktop.id)),
        }
        check();
    }

    async fn check_exit(self: &Rc<Self>, entry: &Rc<Entry>, epoch: i64, proc: &Rc<VoxlProcess>, handled: &Cell<bool>) {
        let machine = &entry.desktop.machine;
        let files = voxl_files(&entry.desktop.layout.dir);
        let exited = machine.exists(&files.exit).await.unwrap_or(false);
        // JS never goes on in the turn of the call.
        after_microtasks(1).await;
        let is_its_own = entry.proc.borrow().as_ref().is_some_and(|current| Rc::ptr_eq(current, proc));
        if !exited || handled.get() || proc.stopping.get() || !self.current(entry, epoch) || !is_its_own {
            return;
        }
        handled.set(true);
        proc.unwatch();
        entry.proc.take();
        let code = parse_int_text(machine.read_text(&files.exit).await.ok().flatten().as_deref());
        let line = voxl_failure_line(&log_tail(machine, &files.log).await);
        if !self.current(entry, epoch) {
            return;
        }
        self.failed(entry, epoch, &exit_reason("voxl exited", code, &line));
    }

    /// voxl failed to start or exited on its own: the stream is `unavailable` (viewers use RFB), and `ready` again after the cooldown while the
    /// binary is there, unless this is the [`MAX_FAILURES`]-th failure within [`FAILURE_WINDOW_MS`]: then it stays so until the stream is
    /// attached again (PATCH, desktop restart).
    fn failed(self: &Rc<Self>, entry: &Rc<Entry>, epoch: i64, reason: &str) {
        let now = now_ms();
        let failures = {
            let mut failures = entry.failures.borrow_mut();
            failures.retain(|at| now - at < FAILURE_WINDOW_MS);
            failures.push(now);
            failures.len()
        };
        let give_up = failures >= MAX_FAILURES;
        let reason = if give_up {
            format!("{reason} (failed {failures} times in a few minutes; choose Fast video again to retry)")
        } else {
            reason.to_owned()
        };
        entry.set_state(DesktopVoxlStreamState::Unavailable, Some(reason));
        entry.clear_retry_timer();
        if !give_up && entry.binary.borrow().is_some() {
            let (this, retried) = (self.clone(), entry.clone());
            let timer = set_timeout(RETRY_AFTER_MS, move || {
                retried.retry_timer.take();
                if !this.current(&retried, epoch)
                    || !retried.is(DesktopVoxlStreamState::Unavailable)
                    || retried.proc.borrow().is_some()
                    || retried.starting.borrow().is_some()
                {
                    return;
                }
                retried.set_state(DesktopVoxlStreamState::Ready, None);
                (this.options.changed)(&retried.desktop.id);
            });
            *entry.retry_timer.borrow_mut() = Some(timer.unref());
        }
        (self.options.changed)(&entry.desktop.id);
    }

    /// After a daemon restart: take over a voxl that still answers, else stop what is left of one.
    async fn adopt_or_clean(self: &Rc<Self>, entry: &Rc<Entry>) -> Result<()> {
        let VoxlDesktop { machine, layout, session, .. } = &entry.desktop;
        let epoch = entry.epoch.get();
        let files = voxl_files(&layout.dir);
        let windows = machine.tmux().list_service_windows(session).await?;
        if !windows.iter().any(|window| window.name == VOXL_WINDOW) {
            return Ok(());
        }
        let saved = parse_voxl_env_file(machine.read_text(&files.env).await?.as_deref());
        let alive = match saved {
            Some(saved) if !machine.exists(&files.exit).await? && healthy(machine, saved.port).await => Some(saved),
            _ => None,
        };
        if !self.current(entry, epoch) {
            return Ok(());
        }
        let Some(alive) = alive else { return self.stop_process(&entry.desktop, None).await };
        let proc = VoxlProcess::new(alive.port, alive.password);
        *entry.proc.borrow_mut() = Some(proc.clone());
        self.watch_exit(entry, epoch, &proc);
        // No viewer survives a daemon restart: it stops unless one comes back within the grace period.
        self.leave(entry, epoch);
        Ok(())
    }

    /// Stop the desktop's voxl window(s): SIGTERM to the group (voxl restores the keymap and exits), SIGKILL after the grace period. A desktop
    /// without one is left alone.
    async fn stop_process(&self, desktop: &VoxlDesktop, proc: Option<&Rc<VoxlProcess>>) -> Result<()> {
        if let Some(proc) = proc {
            proc.stopping.set(true);
            proc.unwatch();
        }
        let VoxlDesktop { machine, layout, session, .. } = desktop;
        if !machine.connected() {
            return Ok(());
        }
        let mut windows = machine.tmux().list_service_windows(session).await.unwrap_or_default();
        windows.retain(|window| window.name == VOXL_WINDOW);
        if windows.is_empty() {
            return Ok(());
        }
        let exit = voxl_files(&layout.dir).exit;
        let owner = DesktopGroupOwner::Argument(layout.dir.clone());
        for window in &windows {
            machine.signal_group(window.pane_pid, SIGTERM, Some(owner.clone())).await?;
        }
        let looked = machine.clone();
        let gone = move || -> LocalBoxFuture<'static, Result<bool>> {
            let (machine, exit) = (looked.clone(), exit.clone());
            Box::pin(async move { machine.exists(&exit).await })
        };
        wait_for(machine, &layout.dir, Rc::new(gone), self.stop_grace_ms).await;
        for window in &windows {
            machine.signal_group(window.pane_pid, SIGKILL, Some(owner.clone())).await?;
        }
        Ok(())
    }
}

/// What `promise` settles with, or `None` when `expired` settled first.
async fn unless_expired<T: Clone>(promise: Promise<T>, expired: &Promise<()>) -> Option<T> {
    match select(promise, expired.clone()).await {
        Either::Left((value, _)) => Some(value),
        Either::Right(_) => None,
    }
}

async fn log_tail(machine: &Rc<dyn DesktopHost>, log: &str) -> String {
    machine.read_tail(log, LOG_TAIL_BYTES).await.unwrap_or_default()
}

async fn healthy(machine: &Rc<dyn DesktopHost>, port: u16) -> bool {
    match machine.connect_tcp(port).await {
        Ok(stream) => voxl_healthz(stream, port, HEALTHZ_TIMEOUT_MS).await,
        Err(_) => false,
    }
}

/// `<what> (<code>): <line>`.
fn exit_reason(what: &str, code: Option<i64>, line: &str) -> String {
    let code = code.map(|code| format!(" ({code})")).unwrap_or_default();
    if line.is_empty() { format!("{what}{code}.") } else { format!("{what}{code}: {line}") }
}

/// The integer a small status file (`ready`, `.pgid`, `.exit`) holds, or `None`.
pub fn parse_int_text(text: Option<&str>) -> Option<i64> {
    let trimmed = rt::str16::trim(text.unwrap_or_default());
    rt::re!(r"^-?\d+$").test(trimmed).then(|| rt::num::number(trimmed) as i64)
}

#[cfg(test)]
#[path = "voxl_streams_integration_test.rs"]
mod voxl_streams_integration_test;
