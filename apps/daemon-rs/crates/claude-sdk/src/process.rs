//! The CLI's process: `SpawnedProcess`, and the built-in spawn.
use crate::options::OnStderr;
use rt::abort::AbortSignal;
use rt::env::Env;
use rt::events::{Emitter, Subscription};
use rt::process::{ChildProcess, Signal, spawn};
use rt::stream::{Readable, Writable};
use rt::{Error, Result, str16};
use std::cell::RefCell;
use std::rc::Rc;

/// How long an exit waits for stderr to close.
const STDERR_GRACE_MS: i64 = 200;
/// How much of stderr an exit error quotes.
const STDERR_TAIL: usize = 2048;

/// `SpawnOptions`: what `spawn_claude_code_process` is to start.
#[derive(Clone)]
pub struct SpawnOptions {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    /// The complete environment.
    pub env: Env,
    /// Not the caller's `abort_controller`: it aborts once an aborted query's process has exited, or had its 2 s to.
    pub signal: AbortSignal,
}

/// A listener of a process's `exit`: `(code, signal)`.
pub type OnExit = Box<dyn Fn(Option<i64>, Option<Signal>)>;

/// `SpawnedProcess`: a running CLI. [`ChildProcess`] is one.
pub trait SpawnedProcess {
    fn stdin(&self) -> Writable;
    fn stdout(&self) -> Readable;
    /// A signal was sent.
    fn killed(&self) -> bool;
    /// Set before `exit` is told.
    fn exit_code(&self) -> Option<i64>;
    /// Set before `exit` is told; `None` always, for one that does not know.
    fn signal_code(&self) -> Option<Signal> {
        None
    }
    /// Its pid, for one that has it: not in the SDK's interface, but a Node `ChildProcess` carries it.
    fn pid(&self) -> Option<i64> {
        None
    }
    fn kill(&self, signal: Signal) -> bool;
    /// `on("exit", (code, signal) => …)`: once, when it ended. Output may still come.
    fn on_exit(&self, f: OnExit) -> Subscription;
    /// `on("error", f)`: it could not start.
    fn on_error(&self, f: Box<dyn Fn(&Error)>) -> Subscription;
}
impl SpawnedProcess for ChildProcess {
    fn stdin(&self) -> Writable {
        ChildProcess::stdin(self)
    }
    fn stdout(&self) -> Readable {
        ChildProcess::stdout(self)
    }
    fn killed(&self) -> bool {
        ChildProcess::killed(self)
    }
    fn exit_code(&self) -> Option<i64> {
        ChildProcess::exit_code(self)
    }
    fn signal_code(&self) -> Option<Signal> {
        ChildProcess::signal_code(self)
    }
    fn pid(&self) -> Option<i64> {
        self.pid
    }
    fn kill(&self, signal: Signal) -> bool {
        ChildProcess::kill(self, signal)
    }
    fn on_exit(&self, f: OnExit) -> Subscription {
        ChildProcess::on_exit(self, f)
    }
    fn on_error(&self, f: Box<dyn Fn(&Error)>) -> Subscription {
        ChildProcess::on_error(self, f)
    }
}

/// `Options.spawnClaudeCodeProcess`. An `Err` is thrown by `query()`.
pub type SpawnClaudeCodeProcess = Rc<dyn Fn(SpawnOptions) -> Result<Rc<dyn SpawnedProcess>>>;

/// The built-in spawn: a child of this process, whose stderr goes to `on_stderr` and whose exit waits for stderr's end.
pub(crate) struct LocalProcess {
    child: ChildProcess,
    exit: Emitter<(Option<i64>, Option<Signal>)>,
    tail: RefCell<String>,
}
impl LocalProcess {
    pub fn spawn(options: SpawnOptions, on_stderr: Option<OnStderr>) -> Result<Rc<Self>> {
        let SpawnOptions { command, args, cwd, env, signal } = options;
        let child = spawn(&command, &args, rt::process::SpawnOptions { cwd, env: Some(env), signal: Some(signal), ..Default::default() })?;
        let this = Rc::new(Self { child: child.clone(), exit: Emitter::new(), tail: RefCell::default() });
        let stderr = child.stderr();
        let weak = Rc::downgrade(&this);
        stderr.on_text(move |text| {
            if let Some(this) = weak.upgrade() {
                let mut tail = this.tail.borrow_mut();
                tail.push_str(text);
                let over = str16::len(&tail) as i64 - STDERR_TAIL as i64;
                if over > 0 {
                    *tail = str16::slice(&tail, -(STDERR_TAIL as i64), i64::MAX).to_string();
                }
            }
            if let Some(f) = &on_stderr {
                f(text);
            }
        });
        // A read that fails ends it like any other.
        stderr.on_error(|_| {});
        let held = this.clone();
        child.on_exit(move |code, signal| {
            let (this, stderr) = (held.clone(), stderr.clone());
            rt::spawn(async move {
                if !stderr.closed() {
                    let _ = rt::time::timeout(STDERR_GRACE_MS, stderr.once(rt::stream::Event::Close)).await;
                }
                this.exit.emit(&(code, signal));
            })
            .detach();
        });
        Ok(this)
    }
    /// The end of what it wrote to stderr.
    pub fn stderr_tail(&self) -> String {
        str16::trim(&self.tail.borrow()).to_string()
    }
}
impl SpawnedProcess for LocalProcess {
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
