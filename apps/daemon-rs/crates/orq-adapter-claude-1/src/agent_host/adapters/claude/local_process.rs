//! Port of apps/daemon/src/agent-host/adapters/claude/local-process.ts
//!
//! Claude adapter: the Agent SDK's `spawnClaudeCodeProcess` hook for a local session: the CLI the SDK would spawn, started through
//! the host-death lifeline (`support/lifeline.rs`) in a process group of its own.
//!
//! Without it the SDK spawns the CLI in the host's own process group, and a CLI whose host died finishes its turn after its pipes
//! close, beside the turn the next host resumes.
//!
//! Three things the SDK's own spawn did are kept here:
//! - stderr: the SDK never reads it from a custom spawner, so it is handed to the session's `stderr` callback (the §3.1 capture);
//! - `exit` waits for stderr to close, at most `EXIT_AFTER_STDERR_MS` (the SDK's `sdk-exit-after-stderr-drained`), so the CLI's last
//!   fatal line reaches the capture before the session handles the end of its stream;
//! - the abort `signal`, passed to `spawn` exactly as the SDK passes it.
//!
//! `kill()` signals the CLI alone; the group is stopped by the lifeline only when the host is gone. Windows has no lifeline: there
//! the option is not set and the SDK spawns as it always did.
use claude_sdk::{OnExit, OnStderr, SpawnClaudeCodeProcess, SpawnOptions, SpawnedProcess};
use orq_agent_host_support_1::agent_host::support::lifeline::{lifeline_launch, release_lifeline};
use rt::events::{Emitter, Subscription};
use rt::process::{self, ChildProcess, Signal, Stdio};
use rt::stream::{Readable, Writable};
use rt::time::{Timer, set_timeout};
use rt::{Env, Error};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// How long `exit` may wait for stderr to close: the SDK's own spawner's cap (0.3.278).
const EXIT_AFTER_STDERR_MS: i64 = 200;

/// A [`SpawnedProcess`] over the lifeline-wrapped CLI: the child read through, except that `exit` is emitted once stderr has closed (or
/// [`EXIT_AFTER_STDERR_MS`] after the exit). `exit_code` / `signal_code` read the child's own, as the SDK's spawner does.
struct ClaudeLocalProcess {
    child: ChildProcess,
    exit: Emitter<(Option<i64>, Option<Signal>)>,
    exited: Cell<Option<(Option<i64>, Option<Signal>)>>,
    stderr_closed: Cell<bool>,
    emitted: Cell<bool>,
    timer: RefCell<Option<Timer>>,
}

impl ClaudeLocalProcess {
    fn new(child: ChildProcess) -> Rc<Self> {
        let this = Rc::new(Self {
            exit: Emitter::new(),
            exited: Cell::new(None),
            stderr_closed: Cell::new(child.stderr.is_none()),
            emitted: Cell::new(false),
            timer: RefCell::new(None),
            child,
        });
        if let Some(stderr) = &this.child.stderr {
            let this = this.clone();
            stderr.once_close(move || {
                this.stderr_closed.set(true);
                this.emit_exit();
            });
        }
        let held = this.clone();
        this.child.once_exit(move |code, signal| {
            held.exited.set(Some((code, signal)));
            if held.stderr_closed.get() {
                held.emit_exit();
                return;
            }
            // A grandchild may hold stderr open: the exit is reported anyway.
            let late = held.clone();
            *held.timer.borrow_mut() = Some(set_timeout(EXIT_AFTER_STDERR_MS, move || late.emit_exit()).unref());
        });
        // An error no one listens to would end the host.
        this.child.on_error(|_| {});
        this
    }

    fn emit_exit(&self) {
        let Some(exited) = self.exited.get().filter(|_| !self.emitted.get()) else {
            return;
        };
        self.emitted.set(true);
        if let Some(timer) = self.timer.take() {
            timer.clear();
        }
        self.exit.emit(&exited);
    }
}

impl SpawnedProcess for ClaudeLocalProcess {
    fn stdin(&self) -> Writable {
        self.child.stdin()
    }
    fn stdout(&self) -> Readable {
        self.child.stdout()
    }
    fn killed(&self) -> bool {
        self.child.killed()
    }
    fn exit_code(&self) -> Option<i64> {
        self.child.exit_code()
    }
    fn signal_code(&self) -> Option<Signal> {
        self.child.signal_code()
    }
    fn pid(&self) -> Option<i64> {
        self.child.pid
    }
    fn kill(&self, signal: Signal) -> bool {
        self.child.kill(signal)
    }
    fn on_exit(&self, f: OnExit) -> Subscription {
        self.exit.once(move |(code, signal)| f(*code, *signal))
    }
    fn on_error(&self, f: Box<dyn Fn(&Error)>) -> Subscription {
        self.child.on_error(f)
    }
}

/// The hook for one session, or `None` where the lifeline does not apply. `stderr` receives the CLI's stderr as text. The process it
/// answers has the CLI's pid (the lifeline wrapper exec'd into it) in [`SpawnedProcess::pid`].
pub fn claude_lifeline_spawner(stderr: OnStderr) -> Option<SpawnClaudeCodeProcess> {
    lifeline_launch("claude", &[], &Env::new())?;
    Some(Rc::new(move |options: SpawnOptions| {
        let SpawnOptions { command, args, cwd, env, signal } = options;
        let launch = lifeline_launch(&command, &args, &env)
            .ok_or_else(|| Error::type_error("Cannot read properties of null (reading 'command')"))?;
        let child = process::spawn(
            &launch.command,
            &launch.args,
            process::SpawnOptions {
                cwd,
                env: Some(env),
                signal: Some(signal),
                stdio: [Stdio::Pipe; 4].into(),
                detached: true,
                ..Default::default()
            },
        )?;
        if let Some(output) = &child.stderr {
            let stderr = stderr.clone();
            output.on_text(move |chunk| stderr(chunk));
        }
        // Ended while the host lives: its watcher goes without signalling anything.
        let lifeline = child.stdio.get(3).cloned().flatten();
        child.once_exit(move |_, _| release_lifeline(lifeline.as_deref()));
        let process: Rc<dyn SpawnedProcess> = ClaudeLocalProcess::new(child);
        Ok(process)
    }))
}

#[cfg(test)]
#[path = "local_process_test.rs"]
mod local_process_test;
