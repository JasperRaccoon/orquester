//! Port of apps/daemon/src/agent-host/boxes/remote-child.ts
//!
//! A provider child that runs in a box (spec 2026-10-19 §8.5): the remote variant of `spawn_provider_child` (`support/spawn.rs`),
//! with the same [`ProviderChild`], so a session drives it exactly as it drives a local child.
//!
//! - The process is `orq-agent`'s ([`BoxConnection::exec`]). Its stdio are the channel's streams, re-exposed through pass-throughs
//!   that outlive any one channel.
//! - `kill()` is SIGTERM then SIGKILL on the grace deadline, sent to the box (`BoxProcess::kill`, or `proc.signal` while no channel is
//!   open). There is no local pid: `pid` is `None` and `box_` names the process instead, so nothing on this machine ever signals it or
//!   reads its `/proc`, and no nice wrapper is applied.
//! - **Detached** (`detach`, every agent CLI): a dropped link (a daemon restart, a network blip) does not end the process. The box
//!   emits `detached`; this child waits for the link to come back and reattaches with `attach(proc_id, offset)`, where `offset` counts
//!   every stdout and stderr byte already received (the protocol's own offset, emission order). Input written meanwhile is held and
//!   delivered after the reattach. A link that does not come back within the reattach deadline ends the child as `SIGHUP`, as a dropped
//!   local terminal would. A channel lost before it opened (`BOX_DISCONNECTED`: the link went away again) is a detach too.
//! - **A refused reattach** settles from the box's process list. One that `orq-agent` restarted under is listed `lost` (it was stopped,
//!   or had ended): it ends with the signal that stopped it. One the box has no record of ends as `SIGHUP`. Either way one
//!   `[orquester]` line on stderr says why, so the session's error names the cause. An end the box reports with neither an exit code
//!   nor a signal is never taken for a clean exit: it ends as `SIGHUP`, saying so.
//! - **Output is never skipped.** The box's buffer may have moved past the offset (an attach reports `droppedBytes`, or a viewer overran
//!   it, `OUTPUT_OVERRUN`): the agent CLI's protocol stream now has a hole, so the child is ended (the process in the box SIGKILLed, the
//!   exit `SIGKILL`) with a notice, rather than resynchronised on corrupt input. Any other failure of an open channel ends it the same
//!   way.
//! - `exited` resolves exactly once; a finished detached process is released (`proc.release`) so the box frees its buffer.
use orq_agent_host_session_tools_1::agent_host::support::spawn::{ChildExitReason, DEFAULT_KILL_GRACE_MS, ProviderChild, ProviderChildBox};
use orq_api_5::api_pkg::{BoxDetachSpec, BoxNoParams, BoxProcReleaseParams, BoxProcSignalParams, box_methods};
use orq_boxes_1::boxes::contracts::{BoxConnection, BoxConnectionExt, BoxExecOptions, BoxExit, BoxProcess, BoxProcessExt};
use orq_boxes_client_1::boxes::client::mux::BOX_DISCONNECTED;
use rt::events::Subscription;
use rt::process::{SIGHUP, SIGKILL, Signal};
use rt::stream::PassThrough;
use rt::time::{Timer, set_timeout};
use rt::{Deferred, Env, Error, Promise};
use std::cell::{Cell, RefCell};
use std::fmt;
use std::ops::Deref;
use std::rc::Rc;

/// The output buffer a detached child asks the box to keep (`orq-agent`'s default is 4 MiB). It only fills while the daemon reads
/// slower than the CLI writes, and an overrun ends the CLI: a Codex with many subagents outran 4 MiB on a busy host. It grows as used,
/// so it costs nothing while the daemon keeps up.
const DETACHED_BUFFER_BYTES: i64 = 128 * 1024 * 1024;

/// How long a detached child waits for its box link to come back (spec §9.2 decides the box's fate).
pub const BOX_REATTACH_DEADLINE_MS: i64 = 15 * 60_000;

/// After the box reports the exit, how long the output streams may still take to end. The protocol sends `exit` after all output, so
/// this only bounds a channel that never closes: a deadline, not a timing guess.
const EXIT_DRAIN_GRACE_MS: i64 = 1_000;

/// orq-agent's close code for a viewer that fell behind the process's output buffer.
const OUTPUT_OVERRUN: &str = "OUTPUT_OVERRUN";

/// Neither an exit code nor a signal: the box could not tell how the process ended, which is never a clean exit.
const NO_EXIT_STATUS: &str = "the box reported no exit code or signal for this process, so how it ended is unknown";

/// What [`spawn_box_child`] starts. [`Self::new`] takes the required fields; set the rest on the result.
#[derive(Clone)]
pub struct SpawnBoxChildOptions {
    pub connection: Rc<dyn BoxConnection>,
    /// The BOX path (or bare name resolved by the box's own PATH) of the executable.
    pub command: String,
    pub args: Vec<String>,
    /// Merged over `orq-agent`'s own environment (box-shaped: `boxes/box_env.rs`).
    pub env: Env,
    /// Removed from `orq-agent`'s environment first.
    pub env_unset: Vec<String>,
    /// BOX path.
    pub cwd: String,
    /// Overrides `DEFAULT_KILL_GRACE_MS`.
    pub kill_grace_ms: Option<i64>,
    /// Keep running across disconnects under this id (agent CLIs). `None`: a short command.
    pub detach: Option<BoxDetachSpec>,
    /// Overrides [`BOX_REATTACH_DEADLINE_MS`].
    pub reattach_timeout_ms: Option<i64>,
    /// One line for the session's log: a detach, a reattach, a lost process. Never output bytes.
    pub on_notice: Option<Rc<dyn Fn(&str)>>,
}
impl SpawnBoxChildOptions {
    /// A short command with `orq-agent`'s own environment.
    pub fn new(connection: Rc<dyn BoxConnection>, command: impl Into<String>, args: Vec<String>, cwd: impl Into<String>) -> Self {
        Self {
            connection,
            command: command.into(),
            args,
            env: Env::new(),
            env_unset: Vec::new(),
            cwd: cwd.into(),
            kill_grace_ms: None,
            detach: None,
            reattach_timeout_ms: None,
            on_notice: None,
        }
    }
}

/// A [`ProviderChild`] running in a box: derefs to it, and `child` is what a session that takes either kind holds. A clone is the same
/// child.
#[derive(Clone)]
pub struct BoxProviderChild {
    pub child: Rc<ProviderChild>,
    /// TS `child.box`: the process in the box (the same value as the [`ProviderChild`]'s optional one).
    pub box_: ProviderChildBox,
    /// [`Self::signal`].
    pub signal: Rc<dyn Fn(Signal) -> bool>,
}
impl BoxProviderChild {
    /// Send one signal now, without the escalation `kill()` arms. False once the child has ended.
    pub fn signal(&self, signal: Signal) -> bool {
        (self.signal)(signal)
    }
}
impl Deref for BoxProviderChild {
    type Target = ProviderChild;
    fn deref(&self) -> &ProviderChild {
        &self.child
    }
}
impl From<BoxProviderChild> for Rc<ProviderChild> {
    fn from(child: BoxProviderChild) -> Self {
        child.child
    }
}
impl fmt::Debug for BoxProviderChild {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BoxProviderChild").field("box", &self.box_).finish_non_exhaustive()
    }
}

/// A signal by the name the box sent. One this host has no number for reads as `SIGHUP`, like an end the box could not tell.
fn signal_named(name: &str) -> Signal {
    Signal::from_name(name).unwrap_or(SIGHUP)
}

fn exit_of(exit: &BoxExit) -> ChildExitReason {
    match (&exit.signal, exit.code) {
        (Some(signal), _) => ChildExitReason::Signal { signal: signal_named(signal) },
        (None, None) => ChildExitReason::Signal { signal: SIGHUP },
        (None, Some(code)) => ChildExitReason::Exit { code },
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HookMode {
    Spawn,
    Attach,
}

/// One process (a spawn's or an attach's viewer) wired to the child's streams.
struct Hook {
    proc: Rc<dyn BoxProcess>,
    mode: HookMode,
    opened: Cell<bool>,
    out_ended: Cell<bool>,
    err_ended: Cell<bool>,
    exit_info: RefCell<Option<BoxExit>>,
    drain_timer: RefCell<Option<Timer>>,
    listeners: RefCell<Vec<Subscription>>,
}

/// The state behind a [`BoxProviderChild`]. The process it is hooked to (or the wait for the link) keeps it alive, whether or not the
/// caller still holds the child; its own streams hold it weakly.
struct BoxChild {
    connection: Rc<dyn BoxConnection>,
    proc_id: String,
    grace: i64,
    detached: bool,
    reattach_timeout_ms: i64,
    on_notice: Option<Rc<dyn Fn(&str)>>,
    stdin: PassThrough,
    stdout: PassThrough,
    stderr: PassThrough,
    reason: RefCell<Option<ChildExitReason>>,
    settle: Deferred<ChildExitReason>,
    /// What the streams are wired to now; `None` while detached.
    current: RefCell<Option<Rc<Hook>>>,
    /// stdout + stderr bytes received, the reattach offset.
    received: Cell<i64>,
    stdin_ended: Cell<bool>,
    /// A signal asked for while no channel could carry it.
    pending_signal: Cell<Option<Signal>>,
    stop_waiting: RefCell<Option<Box<dyn FnOnce()>>>,
    /// The output can no longer be followed; the box process is being ended.
    ending: Cell<bool>,
    killing: RefCell<Option<Promise<ChildExitReason>>>,
}
impl BoxChild {
    fn has_ended(&self) -> bool {
        self.reason.borrow().is_some()
    }
    fn notice(&self, message: &str) {
        if let Some(notice) = &self.on_notice {
            notice(&format!("box process {}: {message}", self.proc_id));
        }
    }
    fn stop_waiting(&self) {
        let stop = self.stop_waiting.take();
        if let Some(stop) = stop {
            stop();
        }
    }
    fn current(&self) -> Option<Rc<Hook>> {
        self.current.borrow().clone()
    }
    fn unhook_current(&self) {
        if let Some(hook) = self.current() {
            self.unhook(&hook);
        }
    }

    fn finish(&self, next: ChildExitReason) {
        if self.has_ended() {
            return;
        }
        self.reason.replace(Some(next.clone()));
        self.unhook_current();
        self.stop_waiting();
        self.stdout.end();
        self.stderr.end();
        self.stdin.resume();
        self.settle.resolve(next);
        if self.detached {
            let (connection, proc_id) = (self.connection.clone(), self.proc_id.clone());
            rt::spawn(async move {
                let _ = connection.request(box_methods::ProcRelease, BoxProcReleaseParams { proc_id }, Default::default()).await;
            })
            .detach();
        }
    }

    fn listen_stdin(self: &Rc<Self>) {
        let this = Rc::downgrade(self);
        self.stdin.on_data(move |chunk| {
            let Some(child) = this.upgrade() else { return };
            let Some(target) = child.current() else { return };
            let input = target.proc.stdin();
            if input.write(chunk) {
                return;
            }
            child.stdin.pause();
            let (this, target) = (this.clone(), Rc::downgrade(&target));
            input.once_drain(move || {
                if let (Some(child), Some(target)) = (this.upgrade(), target.upgrade())
                    && child.current().is_some_and(|current| Rc::ptr_eq(&current, &target))
                {
                    child.stdin.resume();
                }
            });
        });
        let this = Rc::downgrade(self);
        self.stdin.on_end(move || {
            let Some(child) = this.upgrade() else { return };
            child.stdin_ended.set(true);
            if let Some(target) = child.current() {
                target.proc.stdin().end();
            }
        });
        self.stdin.on_error(|_| ());
    }

    /// Resolves once `live` (or, without one, a fresh viewer of the process) reports its end, or after `grace`.
    async fn wait_box_exit(&self, live: Option<Rc<dyn BoxProcess>>) {
        let viewer = match live {
            Some(proc) => proc,
            None => match self.connection.attach(&self.proc_id, self.received.get()) {
                Ok(viewer) => viewer,
                Err(_) => return,
            },
        };
        let done: Deferred<()> = Deferred::new();
        let end = || {
            let done = done.clone();
            move || {
                done.resolve(());
            }
        };
        let timer = set_timeout(self.grace, end());
        // Its output is of no use any more: let it flow so the box can finish.
        viewer.stdout().resume();
        viewer.stderr().resume();
        viewer.stdin().on_error(|_| ());
        let (exited, failed) = (end(), end());
        let listeners = [viewer.on_exit(move |_, _| exited()), viewer.on_error(move |_| failed()), viewer.on_detached(end())];
        done.promise().await;
        timer.clear();
        listeners.iter().for_each(Subscription::off);
    }

    /// The output stream has a hole (or its channel failed): what the CLI says next cannot be trusted, so end the process in the box and
    /// the child with it. `live` is a still-open channel to the process, to watch its end on.
    fn end_desynced(self: &Rc<Self>, why: &str, live: Option<Rc<dyn BoxProcess>>) {
        if self.has_ended() || self.ending.replace(true) {
            return;
        }
        self.stop_waiting();
        self.unhook_current();
        self.notice(&format!("{why}; ending it"));
        if !self.detached {
            // A process that is not detached is hung up by the box when its channel ends.
            return self.finish(ChildExitReason::Signal { signal: SIGHUP });
        }
        let this = self.clone();
        rt::spawn(async move {
            let _ = this.signal_in_box(SIGKILL).await;
            // Released only once it has ended (a running process cannot be).
            this.wait_box_exit(live).await;
            this.finish(ChildExitReason::Signal { signal: SIGKILL });
        })
        .detach();
    }

    async fn signal_in_box(&self, signal: Signal) -> rt::Result<()> {
        let params = BoxProcSignalParams { proc_id: self.proc_id.clone(), signal: signal.name().to_owned() };
        self.connection.request(box_methods::ProcSignal, params, Default::default()).await
    }

    /// One line on the child's stderr, where the session's error excerpt reads it.
    fn explain(&self, text: &str) {
        if !self.stderr.writable_ended() {
            self.stderr.write(format!("[orquester] {text}\n"));
        }
    }

    /// End as the box reported, saying so on stderr when it reported no status at all.
    fn finish_as_reported(&self, exit: &BoxExit) {
        if exit.code.is_none() && exit.signal.is_none() {
            self.notice(NO_EXIT_STATUS);
            self.explain(NO_EXIT_STATUS);
        }
        self.finish(exit_of(exit));
    }

    /// Settle a detached process the box no longer streams: from its last known state.
    async fn settle_from_box(self: Rc<Self>, why: String) {
        let listed = self.connection.request(box_methods::ProcList, BoxNoParams {}, Default::default()).await.ok();
        let entry = listed.iter().flatten().find(|proc| proc.proc_id == self.proc_id);
        if let Some((entry, lost)) = entry.and_then(|entry| Some((entry, entry.lost.as_deref()?))) {
            self.notice(lost);
            self.explain(lost);
            return self.finish(ChildExitReason::Signal { signal: entry.signal.as_deref().map_or(SIGHUP, signal_named) });
        }
        if let Some(entry) = entry.filter(|entry| !entry.running) {
            return self.finish_as_reported(&BoxExit { code: entry.exit_code, signal: entry.signal.clone() });
        }
        self.notice(&why);
        if listed.is_some() && entry.is_none() {
            self.explain("the box no longer knows this process (orq-agent restarted there), so its output could not be followed");
        } else {
            self.explain(&format!("the box process could not be reattached ({why})"));
        }
        self.finish(ChildExitReason::Signal { signal: SIGHUP });
    }

    fn hook(self: &Rc<Self>, proc: Rc<dyn BoxProcess>, mode: HookMode) {
        let hook = Rc::new(Hook {
            proc: proc.clone(),
            mode,
            opened: Cell::new(false),
            out_ended: Cell::new(false),
            err_ended: Cell::new(false),
            exit_info: RefCell::default(),
            drain_timer: RefCell::default(),
            listeners: RefCell::default(),
        });
        let both = || (self.clone(), hook.clone());
        let mut listeners = Vec::new();
        let (child, own) = both();
        listeners.push(proc.stdout().on_data(move |chunk| {
            own.opened.set(true);
            child.received.set(child.received.get() + chunk.len() as i64);
            child.stdout.write(chunk);
        }));
        let (child, own) = both();
        listeners.push(proc.stderr().on_data(move |chunk| {
            own.opened.set(true);
            child.received.set(child.received.get() + chunk.len() as i64);
            child.stderr.write(chunk);
        }));
        let (child, own) = both();
        listeners.push(proc.stdout().once_end(move || {
            own.out_ended.set(true);
            child.maybe_finish(&own);
        }));
        let (child, own) = both();
        listeners.push(proc.stderr().once_end(move || {
            own.err_ended.set(true);
            child.maybe_finish(&own);
        }));
        proc.stdin().on_error(|_| ());
        let (child, own) = both();
        listeners.push(proc.on_spawn(move || child.on_spawn(&own)));
        let (child, own) = both();
        listeners.push(proc.on_exit(move |code, signal| child.on_exit(&own, BoxExit { code, signal: signal.map(str::to_owned) })));
        let (child, own) = both();
        listeners.push(proc.on_error(move |error| child.on_error(&own, error)));
        let (child, own) = both();
        listeners.push(proc.on_detached(move || child.on_detached(&own)));
        hook.listeners.replace(listeners);
        self.current.replace(Some(hook));
        if self.stdin_ended.get() {
            proc.stdin().end();
        }
        self.stdin.resume();
        if let Some(signal) = self.pending_signal.take() {
            proc.kill(Some(signal));
        }
    }

    fn unhook(&self, hook: &Rc<Hook>) {
        hook.listeners.take().iter().for_each(Subscription::off);
        if let Some(timer) = &*hook.drain_timer.borrow() {
            timer.clear();
        }
        if self.current().is_some_and(|current| Rc::ptr_eq(&current, hook)) {
            self.current.take();
            self.stdin.pause();
        }
    }

    fn maybe_finish(&self, hook: &Hook) {
        let exit = hook.exit_info.borrow().clone();
        if let Some(exit) = exit.filter(|_| hook.out_ended.get() && hook.err_ended.get()) {
            self.finish_as_reported(&exit);
        }
    }

    fn on_spawn(self: &Rc<Self>, hook: &Hook) {
        hook.opened.set(true);
        // An attach that starts past the offset asked for lost the bytes in between.
        let received = self.received.get();
        if let Some(offset) = hook.proc.output_offset().filter(|offset| self.detached && *offset != received) {
            let before = if hook.mode == HookMode::Attach { "reattach" } else { "start" };
            let why = format!("{} bytes of its output were dropped by the box before the {before}", offset - received);
            self.end_desynced(&why, Some(hook.proc.clone()));
        }
    }

    fn on_exit(self: &Rc<Self>, hook: &Rc<Hook>, exit: BoxExit) {
        hook.exit_info.replace(Some(exit.clone()));
        self.maybe_finish(hook);
        if !self.has_ended() {
            let this = self.clone();
            hook.drain_timer.replace(Some(set_timeout(EXIT_DRAIN_GRACE_MS, move || this.finish_as_reported(&exit))));
        }
    }

    fn on_error(self: &Rc<Self>, hook: &Rc<Hook>, error: &Error) {
        if self.has_ended() || self.ending.get() {
            return;
        }
        if error.code() == Some(OUTPUT_OVERRUN) {
            return self.end_desynced(&format!("the box dropped output it had not delivered ({})", error.message()), None);
        }
        if hook.opened.get() {
            // The open channel failed: whatever it still carried is lost.
            return self.end_desynced(&format!("its channel failed ({})", error.message()), None);
        }
        if self.detached && error.code() == Some(BOX_DISCONNECTED) {
            // The link went away again before the channel opened: still detached.
            return self.on_detached(hook);
        }
        match hook.mode {
            HookMode::Spawn => self.finish(ChildExitReason::SpawnError { error: error.clone() }),
            HookMode::Attach => {
                // The box refused the reattach: the process is gone, or another channel holds it.
                self.unhook(hook);
                rt::spawn(self.clone().settle_from_box(format!("the box refused the reattach ({})", error.message()))).detach();
            }
        }
    }

    fn on_detached(self: &Rc<Self>, hook: &Rc<Hook>) {
        self.unhook(hook);
        if !self.ending.get() {
            self.wait_for_link();
        }
    }

    /// The link dropped under a detached process: reattach when it is back, within the deadline.
    fn wait_for_link(self: &Rc<Self>) {
        if self.has_ended() {
            return;
        }
        self.notice("the box link dropped; waiting to reattach");
        let (this, attaching) = (self.clone(), Cell::new(false));
        let attach_now = Rc::new(move || {
            if attaching.get() || this.has_ended() || !this.connection.connected() {
                return;
            }
            attaching.set(true);
            let received = this.received.get();
            match this.connection.attach(&this.proc_id, received) {
                Ok(next) => {
                    this.stop_waiting();
                    this.notice(&format!("reattached at offset {received}"));
                    this.hook(next, HookMode::Attach);
                }
                Err(error) => {
                    attaching.set(false);
                    rt::spawn(this.clone().settle_from_box(format!("the reattach failed ({})", error.message()))).detach();
                }
            }
        });
        let attach = attach_now.clone();
        let status = self.connection.on_status(Rc::new(move |connected| {
            if connected {
                attach();
            }
        }));
        let late = self.clone();
        let deadline = set_timeout(self.reattach_timeout_ms, move || {
            late.stop_waiting();
            late.notice("the box did not come back in time");
            late.finish(ChildExitReason::Signal { signal: SIGHUP });
        });
        self.stop_waiting.replace(Some(Box::new(move || {
            status.off();
            deadline.clear();
        })));
        attach_now();
    }

    fn send_signal(self: &Rc<Self>, signal: Signal) -> bool {
        if self.has_ended() {
            return false;
        }
        let connected = self.connection.connected();
        if let Some(hook) = self.current().filter(|_| connected) {
            return hook.proc.kill(Some(signal));
        }
        if self.detached && connected {
            let this = self.clone();
            rt::spawn(async move {
                if this.signal_in_box(signal).await.is_err() {
                    this.pending_signal.set(Some(signal));
                }
            })
            .detach();
            return true;
        }
        // Delivered as soon as a channel carries the process again.
        self.pending_signal.set(Some(signal));
        true
    }

    fn kill(self: &Rc<Self>, signal: Signal) -> Promise<ChildExitReason> {
        let exited = self.settle.promise();
        if self.has_ended() {
            return exited;
        }
        if let Some(killing) = &*self.killing.borrow() {
            return killing.clone();
        }
        self.send_signal(signal);
        let this = self.clone();
        let timer = set_timeout(self.grace, move || {
            this.send_signal(SIGKILL);
        })
        .unref();
        let killing = rt::spawn(async move {
            let reason = exited.await;
            timer.clear();
            reason
        });
        self.killing.replace(Some(killing.clone()));
        killing
    }
}

/// Spawn `command` in the box. Never fails: a refused spawn is a `SpawnError` outcome of `exited`.
pub fn spawn_box_child(options: SpawnBoxChildOptions) -> BoxProviderChild {
    let SpawnBoxChildOptions { connection, command, args, env, env_unset, cwd, kill_grace_ms, detach, reattach_timeout_ms, on_notice } = options;
    let stdin = PassThrough::new();
    // Nothing flows until a process is attached; a write meanwhile is held.
    stdin.pause();
    let child = Rc::new(BoxChild {
        proc_id: detach.as_ref().map_or_else(|| format!("exec-{}", rt::crypto::random_uuid()), |detach| detach.proc_id.clone()),
        grace: kill_grace_ms.unwrap_or(DEFAULT_KILL_GRACE_MS),
        detached: detach.is_some(),
        reattach_timeout_ms: reattach_timeout_ms.unwrap_or(BOX_REATTACH_DEADLINE_MS),
        on_notice,
        stdin,
        stdout: PassThrough::new(),
        stderr: PassThrough::new(),
        reason: RefCell::default(),
        settle: Deferred::new(),
        current: RefCell::default(),
        received: Cell::new(0),
        stdin_ended: Cell::new(false),
        pending_signal: Cell::new(None),
        stop_waiting: RefCell::default(),
        ending: Cell::new(false),
        killing: RefCell::default(),
        connection,
    });
    child.listen_stdin();

    let exec = BoxExecOptions {
        command,
        args,
        cwd: Some(cwd),
        env: Some(env),
        env_unset: (!env_unset.is_empty()).then_some(env_unset),
        detach: detach.map(|detach| BoxDetachSpec { buffer_bytes: detach.buffer_bytes.or(Some(DETACHED_BUFFER_BYTES)), ..detach }),
        ..Default::default()
    };
    match child.connection.exec(exec) {
        Ok(proc) => child.hook(proc, HookMode::Spawn),
        Err(error) => child.finish(ChildExitReason::SpawnError { error }),
    }

    let box_ = ProviderChildBox { box_id: child.connection.box_id().to_owned(), proc_id: child.proc_id.clone() };
    let (ended, how, signalled, killed) = (child.clone(), child.clone(), child.clone(), child.clone());
    BoxProviderChild {
        child: Rc::new(ProviderChild {
            pid: None,
            stdin: child.stdin.as_writable().clone(),
            stdout: child.stdout.as_readable().clone(),
            stderr: child.stderr.as_readable().clone(),
            process: None,
            box_: Some(box_.clone()),
            exited: child.settle.promise(),
            has_exited: Rc::new(move || ended.has_ended()),
            exit_reason: Rc::new(move || how.reason.borrow().clone()),
            kill: Rc::new(move |signal| killed.kill(signal)),
        }),
        box_,
        signal: Rc::new(move |signal| signalled.send_signal(signal)),
    }
}
