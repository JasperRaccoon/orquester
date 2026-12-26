//! Port of apps/daemon/src/agent-host/support/spawn.ts
//!
//! Provider child processes (spec §3.1 "Supervision of provider children").
//!
//! Every child is spawned with an EXPLICIT env (see `env.rs`, never a copy of the process's own), its exit code is watched, and
//! killing is SIGTERM then SIGKILL after a grace deadline. Where the child spawns its own server the whole process **group** is
//! signalled, not just the direct child (§4.5 OpenCode).
//!
//! There is **no restart backoff, by construction** (§3.1): a child that exits is not respawned. The thread's session becomes
//! `stopped`/`error` and the next `sendTurn` starts a fresh one from the persisted cursor. A retry loop would burn an account's
//! rate limit against a problem (a missing binary, a stale login) that only a user action fixes.
use orq_agent_host_support_1::agent_host::support::lifeline::{LifelineLaunch, lifeline_launch, release_lifeline};
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeSessionExitKind, RuntimeSessionState};
use rt::fs::constants::X_OK;
use rt::fs::sync as fs;
use rt::process::{self, ChildProcess, SIGKILL, SIGTERM, Signal, Stdio};
use rt::stream::{Readable, Writable};
use rt::time::set_timeout;
use rt::{Deferred, Env, Error, Promise, Result};
use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;
use std::sync::LazyLock;

/// SIGTERM, then SIGKILL after this long (§3.1 "a short grace").
pub const DEFAULT_KILL_GRACE_MS: i64 = 2_000;

/// The nice value every provider child runs at, and so every build, test run and tool command it starts. The host and the
/// daemon stay at the default, so they keep answering while agent workloads saturate the box (owner incident 2026-10-07: a load
/// of ~180 on 12 CPUs starved the host past its health probes and it was restarted under every live turn).
const PROVIDER_CHILD_NICENESS: i64 = 10;

/// `nice(1)`, where the platform has one. It sets the value before it execs the provider, so every thread the provider later
/// starts inherits it: a `setpriority` after the spawn reaches only the main thread on Linux.
static NICE_BIN: LazyLock<Option<&'static str>> =
    LazyLock::new(|| if cfg!(windows) { None } else { ["/usr/bin/nice", "/bin/nice"].into_iter().find(|path| fs::exists(path)) });

fn is_executable(command: &str) -> bool {
    fs::access(command, X_OK).is_ok()
}

/// The command and args to spawn: the provider under [`NICE_BIN`]. A binary that cannot be executed is spawned bare, so its
/// failure is still a spawn error rather than `nice` exiting 126/127.
fn launch_command(command: &str, args: &[String]) -> LifelineLaunch {
    let bare = || LifelineLaunch { command: command.to_owned(), args: args.to_vec() };
    let Some(nice) = *NICE_BIN else { return bare() };
    if !is_executable(command) {
        return bare();
    }
    let niceness = PROVIDER_CHILD_NICENESS.to_string();
    let wrapped = ["-n", &niceness, command].into_iter().map(str::to_owned).chain(args.iter().cloned()).collect();
    LifelineLaunch { command: nice.to_owned(), args: wrapped }
}

/// What [`spawn_provider_child`] starts.
#[derive(Clone, Default)]
pub struct SpawnProviderChildOptions {
    /// Absolute path to the resolved binary. Never a bare name or an npm shim.
    pub command: String,
    pub args: Vec<String>,
    /// The complete environment. Build it with `build_provider_env`.
    pub env: Env,
    pub cwd: String,
    /// Overrides [`DEFAULT_KILL_GRACE_MS`] for this child.
    pub kill_grace_ms: Option<i64>,
}

/// How a child ended.
#[derive(Clone, Debug)]
pub enum ChildExitReason {
    Exit { code: i64 },
    Signal { signal: Signal },
    SpawnError { error: Error },
}

impl ChildExitReason {
    /// `reason.kind`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Exit { .. } => "exit",
            Self::Signal { .. } => "signal",
            Self::SpawnError { .. } => "spawn-error",
        }
    }
    /// `reason.code`.
    pub fn code(&self) -> Option<i64> {
        match self {
            Self::Exit { code } => Some(*code),
            _ => None,
        }
    }
    /// `reason.signal`.
    pub fn signal(&self) -> Option<Signal> {
        match self {
            Self::Signal { signal } => Some(*signal),
            _ => None,
        }
    }
    /// `reason.error`.
    pub fn error(&self) -> Option<&Error> {
        match self {
            Self::SpawnError { error } => Some(error),
            _ => None,
        }
    }
}

/// Two spawn errors are equal when their code and message are.
impl PartialEq for ChildExitReason {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Exit { code: a }, Self::Exit { code: b }) => a == b,
            (Self::Signal { signal: a }, Self::Signal { signal: b }) => a == b,
            (Self::SpawnError { error: a }, Self::SpawnError { error: b }) => a.code() == b.code() && a.message() == b.message(),
            _ => false,
        }
    }
}

/// `ProviderChild["box"]`: the process of a child that runs in a box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderChildBox {
    pub box_id: String,
    pub proc_id: String,
}

/// A running provider child, local or in a box. Shared as `Rc<ProviderChild>` (`Rc::ptr_eq` is TS's `===`). Every field is
/// public so that a box child (`agent_host/boxes/remote_child.rs`) and the tests' fakes can be built literally; callers use the
/// methods for what TS spells `child.hasExited()`, `child.exitReason()` and `child.kill()`.
pub struct ProviderChild {
    /// The recorded LOCAL pid. `None` when the spawn itself failed, and always for a child running in a box (`box_` below): a
    /// box pid means nothing on this machine, so nothing may signal it or read its `/proc`.
    pub pid: Option<i64>,
    pub stdin: Writable,
    pub stdout: Readable,
    pub stderr: Readable,
    /// The underlying handle, for callers that need its events; `None` for a box child.
    pub process: Option<ChildProcess>,
    /// boxes: set when the child runs in a box (spec 2026-10-19 §8.5): `kill()` goes to `orq-agent`, and the leftover-process
    /// sweep, the nice wrapper and every `/proc` read skip it.
    pub box_: Option<ProviderChildBox>,
    /// Resolves exactly once with how the child ended. A spawn failure is an outcome, not an error, because the caller has to
    /// settle the turn either way (§3.1 "A dead child never leaves a running turn").
    pub exited: Promise<ChildExitReason>,
    /// [`Self::has_exited`].
    pub has_exited: Rc<dyn Fn() -> bool>,
    /// [`Self::exit_reason`].
    pub exit_reason: Rc<dyn Fn() -> Option<ChildExitReason>>,
    /// [`Self::kill_with`].
    pub kill: Rc<dyn Fn(Signal) -> Promise<ChildExitReason>>,
}

impl ProviderChild {
    /// True once `exited` has resolved.
    pub fn has_exited(&self) -> bool {
        (self.has_exited)()
    }
    /// The resolved exit reason, or `None` while the child is alive.
    pub fn exit_reason(&self) -> Option<ChildExitReason> {
        (self.exit_reason)()
    }
    /// SIGTERM, then SIGKILL after the grace deadline. Idempotent, and safe to call after the child has already gone. The
    /// signal is sent before this returns, whether or not the promise is awaited; it resolves once the child is really gone.
    pub fn kill(&self) -> Promise<ChildExitReason> {
        self.kill_with(SIGTERM)
    }
    /// [`Self::kill`] with another first signal.
    pub fn kill_with(&self, signal: Signal) -> Promise<ChildExitReason> {
        (self.kill)(signal)
    }
}

impl fmt::Debug for ProviderChild {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderChild").field("pid", &self.pid).field("box", &self.box_).finish_non_exhaustive()
    }
}

/// Spawn a provider child, its three streams always piped: stderr is **captured, not discarded** (§3.1), and a pipe for stdin
/// is what every one of the four protocols needs. A binary that cannot run is a [`ChildExitReason::SpawnError`] of `exited`;
/// `Err` is only what Node's `spawn` throws for (an argument it refuses).
pub fn spawn_provider_child(options: SpawnProviderChildOptions) -> Result<Rc<ProviderChild>> {
    let SpawnProviderChildOptions { command, args, env, cwd, kill_grace_ms } = options;
    let grace = kill_grace_ms.unwrap_or(DEFAULT_KILL_GRACE_MS);

    let launch = launch_command(&command, &args);
    // The host-death lifeline (`lifeline.rs`) wraps an executable command only: one that cannot run is spawned bare, so its
    // failure stays a spawn error rather than the wrapper's exit 127.
    let lifeline = if is_executable(&command) { lifeline_launch(&launch.command, &launch.args, &env) } else { None };
    let pipes = if lifeline.is_some() { 4 } else { 3 };
    let launch = lifeline.unwrap_or(launch);
    let child = process::spawn(
        &launch.command,
        &launch.args,
        process::SpawnOptions {
            cwd: Some(cwd),
            env: Some(env),
            stdio: vec![Stdio::Pipe; pipes].into(),
            detached: !cfg!(windows),
            // Never a shell: an arg that happens to contain a metacharacter must reach the binary verbatim, and there is
            // nothing here that needs a shell.
            shell: process::Shell::No,
            ..Default::default()
        },
    )?;

    let pid = child.pid;
    let settle: Deferred<ChildExitReason> = Deferred::new();
    let exited = settle.promise();

    // The first outcome wins.
    let finish = settle.clone();
    child.once_error(move |error| {
        finish.resolve(ChildExitReason::SpawnError { error: error.clone() });
    });
    // Ended while the host lives: its watcher goes without signalling anything.
    let pipe = child.stdio.get(3).cloned().flatten();
    child.once_exit(move |_, _| release_lifeline(pipe.as_deref()));
    child.once_close(move |code, signal| {
        settle.resolve(match signal {
            Some(signal) => ChildExitReason::Signal { signal },
            None => ChildExitReason::Exit { code: code.unwrap_or(0) },
        });
    });

    let killing: RefCell<Option<Promise<ChildExitReason>>> = RefCell::new(None);
    let gone = exited.clone();
    let kill = move |signal: Signal| {
        if gone.is_settled() {
            return gone.clone();
        }
        if let Some(killing) = &*killing.borrow() {
            return killing.clone();
        }
        signal_tree(pid, signal);
        let alive = gone.clone();
        let timer = set_timeout(grace, move || {
            if !alive.is_settled() {
                signal_tree(pid, SIGKILL);
            }
        })
        .unref();
        let gone = gone.clone();
        let done = rt::spawn(async move {
            let reason = gone.await;
            timer.clear();
            reason
        });
        *killing.borrow_mut() = Some(done.clone());
        done
    };

    let (has_exited, exit_reason) = (exited.clone(), exited.clone());
    Ok(Rc::new(ProviderChild {
        pid,
        stdin: child.stdin(),
        stdout: child.stdout(),
        stderr: child.stderr(),
        process: Some(child),
        box_: None,
        exited,
        has_exited: Rc::new(move || has_exited.is_settled()),
        exit_reason: Rc::new(move || exit_reason.peek()),
        kill: Rc::new(kill),
    }))
}

/// Signals the whole process group (negative pid), which is what catches a child that spawned its own server (§4.5 OpenCode).
fn signal_tree(pid: Option<i64>, signal: Signal) {
    let Some(pid) = pid else { return };
    // ESRCH: already gone. Any other failure is equally not actionable here: the exit watcher is what decides the outcome.
    let _ = process::kill(-pid, signal);
}

/// What a child's end means for its session: `status` is `Stopped` or `Error`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExitOutcome {
    pub status: RuntimeSessionState,
    pub exit_kind: RuntimeSessionExitKind,
    pub reason: Option<String>,
}

/// The §3.1 exit rule, in one place: a non-zero exit puts the session in `error` and a zero exit in `stopped`; a host-initiated
/// close is `graceful` whatever the code.
pub fn exit_outcome(reason: &ChildExitReason, host_initiated: bool) -> ExitOutcome {
    let described = Some(describe_exit(reason));
    if host_initiated || matches!(reason, ChildExitReason::Exit { code: 0 }) {
        return ExitOutcome { status: RuntimeSessionState::Stopped, exit_kind: RuntimeSessionExitKind::Graceful, reason: described };
    }
    ExitOutcome { status: RuntimeSessionState::Error, exit_kind: RuntimeSessionExitKind::Error, reason: described }
}

/// `exited with code 1`, `killed by SIGKILL`, `failed to spawn: …`.
pub fn describe_exit(reason: &ChildExitReason) -> String {
    match reason {
        ChildExitReason::Exit { code } => format!("exited with code {code}"),
        ChildExitReason::Signal { signal } => format!("killed by {signal}"),
        ChildExitReason::SpawnError { error } => format!("failed to spawn: {}", error.message()),
    }
}

#[cfg(test)]
#[path = "spawn_test.rs"]
mod spawn_test;

#[cfg(test)]
#[path = "spawn_group_test.rs"]
mod spawn_group_test;
