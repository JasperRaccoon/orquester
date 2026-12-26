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
use orq_agent_host_session_tools_1::agent_host::support::spawn::{ProviderChild, ProviderChildBox};
use orq_api_5::api_pkg::BoxDetachSpec;
use orq_boxes_1::boxes::contracts::BoxConnection;
use rt::Env;
use rt::process::Signal;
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

/// Spawn `command` in the box. Never fails: a refused spawn is a `SpawnError` outcome of `exited`.
pub fn spawn_box_child(options: SpawnBoxChildOptions) -> BoxProviderChild {
    todo!()
}
