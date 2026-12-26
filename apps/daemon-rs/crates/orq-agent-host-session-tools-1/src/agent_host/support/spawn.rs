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
use orq_api_agent_chat_13::api_pkg::agent_chat::{RuntimeSessionExitKind, RuntimeSessionState};
use rt::process::{ChildProcess, SIGTERM, Signal};
use rt::stream::{Readable, Writable};
use rt::{Env, Error, Promise, Result};
use std::fmt;
use std::rc::Rc;

/// SIGTERM, then SIGKILL after this long (§3.1 "a short grace").
pub const DEFAULT_KILL_GRACE_MS: i64 = 2_000;

/// The nice value every provider child runs at, and so every build, test run and tool command it starts. The host and the
/// daemon stay at the default, so they keep answering while agent workloads saturate the box (owner incident 2026-10-07: a load
/// of ~180 on 12 CPUs starved the host past its health probes and it was restarted under every live turn).
const PROVIDER_CHILD_NICENESS: i64 = 10;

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
    todo!()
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
    todo!()
}

/// `exited with code 1`, `killed by SIGKILL`, `failed to spawn: …`.
pub fn describe_exit(reason: &ChildExitReason) -> String {
    todo!()
}
