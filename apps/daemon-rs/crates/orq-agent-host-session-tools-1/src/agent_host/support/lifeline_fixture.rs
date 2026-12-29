//! Port of apps/daemon/src/agent-host/support/lifeline.fixture.ts
//!
//! A stand-in agent host for `lifeline_test.rs`: it starts one dummy CLI through the lifeline, `spawn_provider_child`
//! (`provider`) or the Claude SDK hook (`claude`), prints `spawned <pid>`, and then lives until the test kills it. In
//! `graceful` mode the dummy exits by itself first and the fixture prints `released` once the watcher has exited.
//!
//! `lifeline_test.rs` runs it by starting its own test binary again.
use super::spawn::{SpawnProviderChildOptions, spawn_provider_child};
use claude_sdk::SpawnOptions;
use orq_adapter_claude_1::agent_host::adapters::claude::local_process::claude_lifeline_spawner;
use rt::Env;
use rt::abort::AbortController;
use std::convert::Infallible;
use std::fs::File;
use std::io::{Error, Read, Result};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::rc::Rc;

/// The whole process, given `[mode, dummy script for /bin/sh -c, fifo path (the dummy's $0)]`. Never returns.
///
/// It starts the runtime itself: `graceful` needs a pipe the dummy and its watcher inherit at fd 4, and that fd must be taken
/// before the runtime opens its own.
pub fn main(args: &[String]) -> ! {
    let [mode, script, fifo] = args else { panic!("usage: lifeline_fixture <mode> <script> <fifo>") };
    let watcher = (mode == "graceful").then(|| watcher_pipe().expect("a pipe at fd 4"));
    match rt::runtime::run(host(mode, script, fifo, watcher)) {}
}

async fn host(mode: &str, script: &str, fifo: &str, watcher: Option<File>) -> Infallible {
    let env = Env::from([("PATH".to_owned(), rt::process::env_var("PATH").unwrap_or_else(|| "/usr/bin:/bin".to_owned()))]);
    let args = vec!["-c".to_owned(), script.to_owned(), fifo.to_owned()];
    let command = "/bin/sh".to_owned();
    if mode == "claude" {
        let spawner = claude_lifeline_spawner(Rc::new(|_| {})).expect("the lifeline applies here");
        let child = spawner(SpawnOptions { command, args, cwd: None, env, signal: AbortController::new().signal() }).expect("the dummy starts");
        print_line(&format!("spawned {}", pid_text(child.pid())));
        return std::future::pending().await;
    }
    let child = spawn_provider_child(SpawnProviderChildOptions { command, args, env, cwd: "/".to_owned(), ..Default::default() })
        .expect("the dummy starts");
    // Only the watcher keeps fd 4: the graceful dummy closes its copy before it spawns its child, and ours goes here.
    if watcher.is_some() {
        // SAFETY: `watcher_pipe` put the pipe's end there, and nothing else owns it.
        drop(unsafe { OwnedFd::from_raw_fd(WATCHER_FD) });
    }
    print_line(&format!("spawned {}", pid_text(child.pid)));
    if let Some(mut watcher) = watcher {
        child.exited.clone().await;
        // The end of that pipe is the watcher's exit, told without polling /proc.
        let closed = rt::blocking(move || Ok(watcher.read_to_end(&mut Vec::new()).is_ok())).await;
        assert!(matches!(closed, Ok(true)), "fd {WATCHER_FD} reads to its end");
        print_line("released");
    }
    // Lives until killed.
    std::future::pending().await
}

const WATCHER_FD: i32 = 4;

/// A pipe whose write end is fd 4 and inherited by every child; the answer is its read end, which none inherits.
fn watcher_pipe() -> Result<File> {
    let (reader, writer) = std::io::pipe()?;
    // Clear of fd 4 first: either end may be it.
    let reader = above_watcher_fd(reader.into())?;
    let writer = above_watcher_fd(writer.into())?;
    // SAFETY: both are open descriptors; dup2 leaves the copy without FD_CLOEXEC.
    if unsafe { libc::dup2(writer.as_raw_fd(), WATCHER_FD) } == -1 {
        return Err(Error::last_os_error());
    }
    Ok(reader.into())
}

fn above_watcher_fd(fd: OwnedFd) -> Result<OwnedFd> {
    // SAFETY: `fd` is open, and the copy is owned by no one else.
    match unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, WATCHER_FD + 1) } {
        -1 => Err(Error::last_os_error()),
        copy => Ok(unsafe { OwnedFd::from_raw_fd(copy) }),
    }
}

fn pid_text(pid: Option<i64>) -> String {
    pid.map_or_else(|| "undefined".to_owned(), |pid| pid.to_string())
}

fn print_line(line: &str) {
    rt::process::stdout_write(format!("{line}\n"));
}
