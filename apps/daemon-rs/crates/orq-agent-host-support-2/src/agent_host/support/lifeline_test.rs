//! Port of apps/daemon/src/agent-host/support/lifeline.test.ts
//!
//! The host-death lifeline (`lifeline.rs`), live: a stand-in host (`lifeline_fixture.rs`) starts a dummy CLI through it and is then
//! SIGKILLed; the dummy's whole process group must be gone after the graceful and forced-stop steps. Every wait is on an event: the
//! dummies hold a FIFO open for writing, so its reader sees EOF exactly when the last of them died.
//!
//! The stand-in host is this test binary again, running [`stand_in_host`] alone.
use super::{AGENT_LAUNCH_ENV_VAR, RecordedProcess, parse_stat, record_helper_processes, runs};
use orq_agent_host_session_tools_1::agent_host::support::lifeline_fixture;
use orq_agent_host_session_tools_1::agent_host::support::spawn::{ChildExitReason, SpawnProviderChildOptions, spawn_provider_child};
use orq_agent_host_support_1::agent_host::support::lifeline::is_lifeline_watcher;
use rt::fs::{self, sync};
use rt::process::{self, ChildProcess, SIGKILL, SIGTERM, SpawnOptions, Stdio};
use rt::readline::Lines;
use rt::stream::Readable;
use rt::testing::{TempDir, temp_dir};
use rt::{Env, Promise, Result, buffer, re};
use std::cell::RefCell;
use std::rc::Rc;

/// What the stand-in host is started with: `[mode, script, fifo]` as JSON.
const HOST_ARGS: &str = "ORQ_LIFELINE_TEST_HOST";

/// Not a test of its own: the stand-in host, when `start_host` runs this binary.
#[test]
fn stand_in_host() {
    if let Ok(args) = std::env::var(HOST_ARGS) {
        lifeline_fixture::main(&rt::json::parse_as::<Vec<String>>(&args).unwrap());
    }
}

/// The dummy: it and a background child both hold the FIFO ($0) open, then sleep.
const DUMMY: &str = r#"trap 'printf "term\n" >&9; exit 0' TERM; exec 9>"$0"; /bin/sleep 1000 & wait"#;
const DUMMY_IGNORING_TERM: &str = r#"trap '' TERM; exec 9>"$0"; /bin/sleep 1000 & exec /bin/sleep 1000"#;

fn fifo(dir: &TempDir, name: &str) -> String {
    let path = dir.join(name);
    process::exec_file_sync("mkfifo", &[&path], Default::default()).unwrap();
    path
}

/// The live pids in process group `pgid`, read off `/proc`.
fn group_members(pgid: i64) -> Vec<i64> {
    let entries = sync::readdir("/proc").unwrap().into_iter().filter_map(|entry| entry.parse().ok());
    let in_group = |pid: &i64| {
        let stat = sync::read_file_to_string(&format!("/proc/{pid}/stat")).ok().and_then(|stat| parse_stat(&stat));
        stat.is_some_and(|stat| stat.pgid == pgid && stat.state != "Z")
    };
    entries.filter(in_group).collect()
}

struct Host {
    host: ChildProcess,
    /// The dummy's.
    pid: i64,
    lines: Lines,
    /// What the dummies wrote to the FIFO, once the last of them is gone.
    closed: Promise<Result<String>>,
}

/// Whatever a test left behind.
impl Drop for Host {
    fn drop(&mut self) {
        self.host.kill(SIGKILL);
        let _ = process::kill(-self.pid, SIGKILL);
    }
}

/// Starts the stand-in host; answers once the FIFO's reader is open.
async fn start_host(dir: &TempDir, mode: &str, script: &str, path_env: Option<String>) -> Host {
    let path = fifo(dir, "dummies");
    let reader = path.clone();
    let opened = rt::spawn(async move { fs::open(&reader, "r").await.map(Rc::new) });
    let mut env = process::env();
    env.insert(HOST_ARGS.into(), rt::json::stringify(&[mode, script, &path]));
    if let Some(path) = path_env {
        env.insert("PATH".into(), path);
    }
    let options = SpawnOptions { env: Some(env), stdio: [Stdio::Ignore, Stdio::Pipe, Stdio::Inherit].into(), ..Default::default() };
    let this = format!("{}::stand_in_host", module_path!().split_once("::").unwrap().1);
    let host = process::spawn(&process::exec_path(), &["--exact", &this, "--nocapture"], options).unwrap();
    let mut lines = rt::readline::create_interface(&host.stdout()).lines();
    // The test harness writes lines of its own first.
    let pid = loop {
        let line = lines.next().await.expect("the host says what it spawned").unwrap();
        if let Some(found) = re!(r"spawned (\d+)$").exec(&line) {
            break found.get(1).unwrap().parse().unwrap();
        }
    };
    let handle = opened.await.unwrap();
    let closed = rt::spawn(async move {
        let output = handle.read_file_to_string().await;
        handle.close().await?;
        output
    });
    Host { host, pid, lines, closed }
}

async fn the_whole_group_is_stopped(mode: &str) {
    let dir = temp_dir("orq-lifeline-");
    let started = start_host(&dir, mode, DUMMY, None).await;
    assert!(group_members(started.pid).len() >= 2, "the dummy runs in a group of its own");
    started.host.kill(SIGKILL);
    let output = started.closed.clone().await.unwrap();
    assert_eq!(output, "term\n", "the CLI received SIGTERM before its group ended");
}

/// provider: the CLI's whole group is stopped when the host is SIGKILLed
#[cfg(target_os = "linux")]
#[rt::test]
async fn provider_the_whole_group_is_stopped_when_the_host_is_killed() {
    the_whole_group_is_stopped("provider").await;
}

/// claude: the CLI's whole group is stopped when the host is SIGKILLed
#[cfg(target_os = "linux")]
#[rt::test]
async fn claude_the_whole_group_is_stopped_when_the_host_is_killed() {
    the_whole_group_is_stopped("claude").await;
}

/// a group that ignores SIGTERM is SIGKILLed after the grace
#[cfg(target_os = "linux")]
#[rt::test]
async fn a_group_that_ignores_sigterm_is_killed_after_the_grace() {
    let dir = temp_dir("orq-lifeline-");
    // The shell's sleep is a barrier: reaching it proves TERM was sent; releasing it permits KILL.
    let grace_started = fifo(&dir, "started");
    let grace_release = fifo(&dir, "release");
    let sleep = format!("#!/bin/sh\nprintf '%s\\n' \"$1\" > '{grace_started}'\nread -r _ < '{grace_release}'\n");
    let bin = rt::path::dirname(&dir.write("bin/sleep", sleep));
    sync::chmod(&dir.join("bin/sleep"), 0o700).unwrap();
    let grace_entered = rt::spawn(async move { fs::read_file_to_string(&grace_started).await });
    let path = format!("{bin}:{}", process::env_var("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()));
    let started = start_host(&dir, "provider", DUMMY_IGNORING_TERM, Some(path)).await;
    started.host.kill(SIGKILL);
    let requested = grace_entered.await.unwrap();
    assert_eq!(requested, "5\n", "the watcher requests its five-second grace before KILL");
    assert!(!started.closed.is_settled(), "the group remains alive inside its grace period");
    fs::write_file(&grace_release, "\n").await.unwrap();
    started.closed.clone().await.unwrap();
}

/// a CLI that ends while the host lives releases its watcher: nothing is signalled
#[cfg(target_os = "linux")]
#[rt::test]
async fn a_cli_that_ends_while_the_host_lives_releases_its_watcher() {
    let dir = temp_dir("orq-lifeline-");
    // The dummy exits at once, leaving its background child in the group.
    let script = r#"exec 4>&-; exec 9>"$0"; sleep 1000 </dev/null >/dev/null 2>&1 & exit 0"#;
    let mut started = start_host(&dir, "graceful", script, None).await;
    // The fixture's extra inherited pipe closes when the watcher has exited.
    assert_eq!(started.lines.next().await.unwrap().unwrap(), "released");
    let survivors = group_members(started.pid);
    assert_eq!(survivors.len(), 1, "only the background child remains");
    let exited = started.host.exited();
    started.host.kill(SIGKILL);
    exited.await.unwrap();
    assert!(process::kill(survivors[0], 0).is_ok(), "a released lifeline stops nothing");
}

/// the watcher, a marked child of the CLI, is never recorded as one of its helpers
#[cfg(target_os = "linux")]
#[rt::test]
async fn the_watcher_is_never_recorded_as_a_helper() {
    let env = Env::from([
        ("PATH".to_owned(), process::env_var("PATH").unwrap_or_else(|| "/usr/bin:/bin".into())),
        (AGENT_LAUNCH_ENV_VAR.to_owned(), "lifeline-test".to_owned()),
    ]);
    let child = provider("/bin/sh", &["-c", "sleep 1000 & echo ready; wait"], env);
    let mut lines = rt::readline::create_interface(&child.stdout).lines();
    assert_eq!(lines.next().await.unwrap().unwrap(), "ready");
    let pid = child.pid.unwrap();
    let is_watcher = |member: &i64| is_lifeline_watcher(&buffer::to_latin1(&sync::read_file(&format!("/proc/{member}/cmdline")).unwrap()));
    let (watchers, others): (Vec<i64>, Vec<i64>) = group_members(pid).into_iter().filter(|member| *member != pid).partition(is_watcher);
    let stat = parse_stat(&sync::read_file_to_string(&format!("/proc/{pid}/stat")).unwrap()).unwrap();
    let helpers = record_helper_processes(RecordedProcess { pid, starttime: stat.starttime }, &[]).await;
    child.kill().await;
    assert_eq!(watchers.len(), 1, "the CLI's group holds its watcher");
    let helpers: Vec<i64> = helpers.iter().map(|entry| entry.pid).collect();
    assert_eq!(helpers, others, "its `sleep` is a helper, its watcher is not");
}

fn provider(command: &str, args: &[&str], env: Env) -> Rc<orq_agent_host_session_tools_1::agent_host::support::spawn::ProviderChild> {
    let args = args.iter().map(|arg| (*arg).to_owned()).collect();
    spawn_provider_child(SpawnProviderChildOptions { command: command.into(), args, env, cwd: "/".into(), ..Default::default() }).unwrap()
}

fn collect(stream: &Readable) -> Rc<RefCell<Vec<u8>>> {
    let bytes: Rc<RefCell<Vec<u8>>> = Rc::default();
    let into = bytes.clone();
    stream.on_data(move |chunk| into.borrow_mut().extend_from_slice(chunk));
    bytes
}

/// passes odd args verbatim, keeps the exit code, and never hands fd 3 to the CLI
#[rt::test]
async fn passes_odd_args_verbatim_and_keeps_the_exit_code() {
    let odd = ["a b", "$HOME", "'q'", "\"d\"", "x;y", "$(id)", "--"];
    let script = r#"if [ -e /proc/$$/fd/3 ]; then echo open; else echo closed; fi; printf "%s\n" "$@"; exit 7"#;
    let env = Env::from([("PATH".to_owned(), process::env_var("PATH").unwrap_or_default())]);
    let child = provider("/bin/sh", &[&["-c", script, "cli"][..], &odd].concat(), env);
    let output = collect(&child.stdout);
    assert_eq!(child.exited.clone().await, ChildExitReason::Exit { code: 7 });
    let output = buffer::to_utf8(&output.borrow());
    let mut lines: Vec<&str> = output.split('\n').collect();
    assert_eq!(lines.pop(), Some(""));
    let first = lines.remove(0);
    assert!(first == "closed" || !cfg!(target_os = "linux"), "{first}");
    assert_eq!(lines, odd);
}

/// hands the CLI exactly the env it was given: nothing the shell exports by itself
#[rt::test]
async fn hands_the_cli_exactly_the_env_it_was_given() {
    // A PWD the caller sets is kept (sh rewrites one that does not name the cwd).
    for given in [&["PATH=/usr/bin:/bin"][..], &["PATH=/usr/bin:/bin", "PWD=/"]] {
        let env = given.iter().filter_map(|entry| entry.split_once('=')).map(|(key, value)| (key.to_owned(), value.to_owned())).collect();
        let child = provider("/usr/bin/env", &[], env);
        let output = collect(&child.stdout);
        child.exited.clone().await;
        let output = buffer::to_utf8(&output.borrow());
        // macOS's sh exports SHLVL even when it is told not to.
        let mut printed: Vec<&str> = output.trim().split('\n').filter(|line| !cfg!(target_os = "macos") || *line != "SHLVL=0").collect();
        printed.sort();
        assert_eq!(printed, given);
    }
}

/// a graceful kill still ends the CLI once, by SIGTERM
#[rt::test]
async fn a_graceful_kill_still_ends_the_cli_once() {
    let child = provider("/bin/sleep", &["1000"], Env::new());
    assert_eq!(child.kill().await, ChildExitReason::Signal { signal: SIGTERM });
}

/// a command that cannot run is still a spawn error, not the wrapper's exit
#[rt::test]
async fn a_command_that_cannot_run_is_still_a_spawn_error() {
    let dir = temp_dir("orq-lifeline-");
    let child = provider(&dir.join("missing"), &[], Env::new());
    assert_eq!(child.exited.clone().await.kind(), "spawn-error");
}
