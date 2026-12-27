//! Port of apps/daemon/src/agent-host/boxes/claude-process.ts
//!
//! Agent host: the Agent SDK's `spawn_claude_code_process` hook for a box (spec 2026-10-19 §8.5).
//!
//! The SDK still builds the command, flags, cwd and env; this runs them in the box as a detached process ([`spawn_box_child`]) and answers
//! the `SpawnedProcess` the SDK's transport drives. What that transport relies on, and kept here exactly:
//!
//! - `exit_code` / `signal_code` are `None` while the process runs and are set BEFORE `exit` is emitted (its `close()` reads them to decide
//!   whether an exit was already delivered).
//! - `killed` turns true once a signal was sent, as `ChildProcess.killed` does.
//! - `kill(signal)` sends that ONE signal now and answers false once the process has ended: `close()` escalates by itself (stdin EOF, SIGTERM
//!   after ~2 s, SIGKILL 5 s later while `exit_code` is `None`, which a signal death leaves, so a late SIGKILL must be a harmless `false`).
//! - `exit` is emitted once with `(code, signal)`; a spawn failure is `error` with a `spawn …` syscall (the SDK reads that as "failed to
//!   spawn") and no `exit`, as Node's own child does.
//! - The SDK never reads stderr from a custom spawner, so the box's stderr is handed to the session's own `stderr` callback here: the capture
//!   and redaction of §3.1 still see every line.
//! - The forwarded `signal` aborts only after the SDK's graceful window, so an abort is a SIGTERM to the box process, like Node's
//!   `spawn({signal})`.
//!
//! [`spawn_box_child`]: orq_agent_host_orchestration_1::agent_host::boxes::remote_child::spawn_box_child
use claude_sdk::{OnExit, SpawnClaudeCodeProcess, SpawnOptions, SpawnedProcess};
use orq_agent_host_orchestration_1::agent_host::boxes::remote_child::{BoxProviderChild, SpawnBoxChildOptions, spawn_box_child};
use orq_agent_host_session_tools_1::agent_host::support::spawn::ChildExitReason;
use orq_api_5::api_pkg::BoxDetachSpec;
use orq_boxes_1::boxes::contracts::BoxConnection;
use rt::Error;
use rt::events::{Emitter, Subscription};
use rt::process::{SIGTERM, Signal};
use rt::stream::{Readable, Writable};
use std::cell::Cell;
use std::rc::Rc;

/// What [`box_claude_spawner`] spawns with.
#[derive(Clone)]
pub struct BoxClaudeSpawnOptions {
    pub connection: Rc<dyn BoxConnection>,
    /// One detached process id per launch (survives a dropped link).
    pub proc_id: Rc<dyn Fn() -> String>,
    /// The session's stderr capture.
    pub stderr: Option<Rc<dyn Fn(&str)>>,
    /// Removed from `orq-agent`'s own environment (`box_env.rs`'s `unset`).
    pub env_unset: Vec<String>,
    pub on_notice: Option<Rc<dyn Fn(&str)>>,
    /// Overrides the reattach deadline (tests).
    pub reattach_timeout_ms: Option<i64>,
}
impl BoxClaudeSpawnOptions {
    /// `{ connection, procId }`: everything else absent.
    pub fn new(connection: Rc<dyn BoxConnection>, proc_id: Rc<dyn Fn() -> String>) -> Self {
        Self { connection, proc_id, stderr: None, env_unset: Vec::new(), on_notice: None, reattach_timeout_ms: None }
    }
}

/// A `SpawnedProcess` over a box process.
pub struct BoxClaudeProcess {
    pub child: BoxProviderChild,
    killed: Cell<bool>,
    code: Cell<Option<i64>>,
    signal: Cell<Option<Signal>>,
    exit: Emitter<(Option<i64>, Option<Signal>)>,
    error: Emitter<Error>,
}
impl BoxClaudeProcess {
    /// Wires `child`'s stderr to `stderr` and its end to `exit` / `error`. The child's own end keeps the process alive until it is told.
    pub fn new(child: BoxProviderChild, stderr: Option<Rc<dyn Fn(&str)>>) -> Rc<Self> {
        child.stderr.on_text(move |text| {
            if let Some(stderr) = &stderr {
                stderr(text);
            }
        });
        let this = Rc::new(Self {
            child,
            killed: Cell::new(false),
            code: Cell::new(None),
            signal: Cell::new(None),
            exit: Emitter::new(),
            error: Emitter::new(),
        });
        let (process, exited) = (this.clone(), this.child.exited.clone());
        rt::spawn(async move {
            // A child that could not start has already ended: the caller gets to listen first.
            rt::promise::tick().await;
            match exited.await {
                ChildExitReason::SpawnError { error } => {
                    let code = error.code().unwrap_or("ESPAWN");
                    // Heard only by a listener: nobody listening is not an uncaught error.
                    process.error.emit(&Error::new(error.message()).with_prop("syscall", "spawn claude").with_code(code));
                }
                reason => {
                    process.code.set(reason.code());
                    process.signal.set(reason.signal());
                    process.exit.emit(&(process.code.get(), process.signal.get()));
                }
            }
        })
        .detach();
        this
    }
}
impl SpawnedProcess for BoxClaudeProcess {
    fn stdin(&self) -> Writable {
        self.child.stdin.clone()
    }
    fn stdout(&self) -> Readable {
        self.child.stdout.clone()
    }
    fn killed(&self) -> bool {
        self.killed.get()
    }
    fn exit_code(&self) -> Option<i64> {
        self.code.get()
    }
    fn signal_code(&self) -> Option<Signal> {
        self.signal.get()
    }
    fn kill(&self, signal: Signal) -> bool {
        if self.child.has_exited() {
            return false;
        }
        let sent = self.child.signal(signal);
        if sent {
            self.killed.set(true);
        }
        sent
    }
    fn on_exit(&self, f: OnExit) -> Subscription {
        self.exit.on(move |(code, signal)| f(*code, *signal))
    }
    fn on_error(&self, f: Box<dyn Fn(&Error)>) -> Subscription {
        self.error.on(f)
    }
}

/// The `spawn_claude_code_process` option for one box launch. `command`, `args`, `cwd` and `env` arrive already box-shaped: the adapter
/// handed the SDK the box's `claude`, the box cwd and the box env (`box_env.rs`).
pub fn box_claude_spawner(options: BoxClaudeSpawnOptions) -> SpawnClaudeCodeProcess {
    Rc::new(move |spawn: SpawnOptions| {
        let SpawnOptions { command, args, cwd, env, signal } = spawn;
        let cwd = cwd.unwrap_or_else(|| options.connection.sys().home.clone());
        let child = spawn_box_child(SpawnBoxChildOptions {
            env_unset: options.env_unset.iter().filter(|name| !env.contains_key(*name)).cloned().collect(),
            env,
            detach: Some(BoxDetachSpec { proc_id: (options.proc_id)(), buffer_bytes: None }),
            on_notice: options.on_notice.clone(),
            reattach_timeout_ms: options.reattach_timeout_ms,
            ..SpawnBoxChildOptions::new(options.connection.clone(), command, args, cwd)
        });
        let exited = child.exited.clone();
        let process = BoxClaudeProcess::new(child, options.stderr.clone());
        if signal.aborted() {
            process.kill(SIGTERM);
        } else {
            let killed = process.clone();
            let listener = signal.on_abort(move |_| {
                killed.kill(SIGTERM);
            });
            rt::spawn(async move {
                exited.await;
                signal.off(listener);
            })
            .detach();
        }
        Ok(process as Rc<dyn SpawnedProcess>)
    })
}
