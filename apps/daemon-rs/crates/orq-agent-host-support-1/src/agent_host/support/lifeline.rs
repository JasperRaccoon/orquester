//! Port of apps/daemon/src/agent-host/support/lifeline.ts
//!
//! The lifeline that stops a provider CLI when the host dies. After an unexpected host death the next host resumes every
//! turn that still reads running, so a CLI the dead host started must not keep working beside the resumed one.
//!
//! Every local provider CLI is started through a tiny `/bin/sh` wrapper, in a process group of its own (`detached`), with one
//! extra pipe, fd 3, whose other end only the host holds. A watcher in the group blocks reading it:
//! - the host dies → the kernel closes its end → `read` meets a bare EOF and fails → `kill -TERM 0` (the CLI's group, never
//!   the host's), then `kill -KILL 0` after [`LIFELINE_KILL_GRACE_S`];
//! - the CLI ends while the host lives ([`release_lifeline`]) → the host writes one newline and closes → `read` succeeds →
//!   the watcher exits and signals nothing, so a graceful end is never killed twice.
//!
//! The CLI itself never holds fd 3 (`3<&-`), so nothing it starts can keep the lifeline open. The command and its args reach
//! the CLI through `exec "$@"`, never through the script text. Credentials stay in the env. POSIX only.
use rt::Env;
use rt::stream::Duplex;

/// The grace between the watcher's SIGTERM and its SIGKILL of the CLI's group. [`LIFELINE_SCRIPT`] spells it.
pub const LIFELINE_KILL_GRACE_S: i64 = 5;

/// The `argv[0]` the wrapper shows in `ps` (`$0` of the script).
pub const LIFELINE_ARGV0: &str = "orq-lifeline";

/// The wrapper. The names before `--` are what the shell itself exported and the caller's env lacks.
// Adapted from T3 Code (MIT): apps/server/src/orchestration-v2/Adapters/ClaudeAdapterV2.ts
pub const LIFELINE_SCRIPT: &str = concat!(
    "{ trap '' TERM; if read -r _ <&3; then exit 0; fi; kill -TERM 0; sleep 5; kill -KILL 0; } </dev/null >/dev/null 2>&1 &\n",
    "while [ \"$1\" != \"--\" ]; do unset \"$1\"; shift; done; shift\n",
    "exec \"$@\" 3<&-"
);

/// What `sh` exports by itself (dash: `PWD`). A child's env is exactly what the host passed, so the wrapper unsets each of
/// these the caller did not set.
const SHELL_EXPORTED_VARS: [&str; 3] = ["PWD", "OLDPWD", "SHLVL"];

/// Whether `/proc/<pid>/cmdline` (NUL-separated) is a lifeline watcher: the forked subshell keeps the wrapper's own argv after
/// the wrapper execs the CLI. No leftover sweep may take one: killing it while the CLI still runs would leave that CLI working
/// after a host death.
pub fn is_lifeline_watcher(cmdline: &str) -> bool {
    let mut argv = cmdline.split('\0').skip(1);
    argv.next() == Some("-c") && argv.next() == Some(LIFELINE_SCRIPT) && argv.next() == Some(LIFELINE_ARGV0)
}

/// True where the lifeline applies: a POSIX host with `/bin/sh`.
pub const LIFELINE_SUPPORTED: bool = !cfg!(windows);

/// A command to spawn: [`lifeline_launch`]'s answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LifelineLaunch {
    pub command: String,
    pub args: Vec<String>,
}

/// `command args…` wrapped in the lifeline, or `None` where it does not apply. Spawn the result with a fourth stdio pipe and
/// `detached: true`, and call [`release_lifeline`] on that pipe when the child exits.
pub fn lifeline_launch(command: &str, args: &[String], env: &Env) -> Option<LifelineLaunch> {
    if !LIFELINE_SUPPORTED {
        return None;
    }
    let unset = SHELL_EXPORTED_VARS.into_iter().filter(|name| !env.contains_key(*name));
    let wrapper = ["-c", LIFELINE_SCRIPT, LIFELINE_ARGV0].into_iter().chain(unset).chain(["--", command]);
    Some(LifelineLaunch { command: "/bin/sh".to_owned(), args: wrapper.map(str::to_owned).chain(args.iter().cloned()).collect() })
}

/// The CLI ended while the host lives: tell its watcher to go without stopping anything. `pipe` is the child's `stdio[3]`.
/// Idempotent; a watcher already gone (its group killed) is fine.
pub fn release_lifeline(pipe: Option<&Duplex>) {
    let Some(stream) = pipe.filter(|stream| !stream.writable_ended()) else { return };
    // EPIPE: the watcher already went with its group.
    let _ = stream.on_error(|_| {});
    stream.end_with("\n");
}
