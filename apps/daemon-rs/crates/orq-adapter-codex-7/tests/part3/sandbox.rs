//! Port of apps/daemon/src/workflows/sandbox/sandbox.test.ts
use crate::assert_match;
use crate::support::*;
use indexmap::IndexMap;
use orq_agent_host_support_2::agent_host::support::leftover_processes::AGENT_LAUNCH_ENV_VAR;
use orq_html_preview_1::workflows::sandbox::proc::{is_same_process_alive, read_starttime, signal_group_if_ours};
use orq_html_preview_1::workflows::sandbox::sandbox::{DetailedSandboxRunner, SandboxExitDetail, SandboxRunnerOptions, create_sandbox_runner};
use orq_workflows_1::workflows::contracts::{
    Clock, ClockTimer, SandboxHandle, SandboxKind, SandboxResult, SandboxSpawnRequest, SandboxWaitOptions,
};
use orq_workflows_testing_1::workflows::testing::fakes::ManualClock;
use orq_config_3::config_pkg::ShellKind;
use rt::abort::{AbortController, AbortSignal};
use rt::date::Date;
use rt::net;
use rt::path::dirname;
use rt::process::SIGKILL;
use rt::testing::{TempDir, temp_dir};
use rt::{Deferred, env};
#[cfg(target_os = "macos")]
use std::os::fd::AsRawFd;
use std::os::fd::{FromRawFd, OwnedFd};
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;

const MIB: usize = 1024 * 1024;

/// The runner under test, over one temp root.
struct Sandbox {
    root: TempDir,
    runner: Rc<dyn DetailedSandboxRunner>,
}
/// An attempt that ended.
struct Ended {
    exit: SandboxExitDetail,
    handle: SandboxHandle,
    stdout: String,
}
impl Sandbox {
    fn new() -> Self {
        Self::with(SandboxRunnerOptions::default())
    }
    fn with(options: SandboxRunnerOptions) -> Self {
        Self { root: temp_dir("orq-sandbox-test-"), runner: create_sandbox_runner(options) }
    }
    fn request(&self, kind: SandboxKind, source: &str) -> SandboxSpawnRequest {
        let root = self.root.path().to_owned();
        SandboxSpawnRequest {
            kind,
            source: source.into(),
            shell: None,
            cwd: root.clone(),
            env: IndexMap::new(),
            input: None,
            memory_mb: None,
            timeout_ms: 30_000.0,
            attempt_dir: self.root.join("attempt-1"),
            run_id: "run-1".into(),
            workflow_id: "wf-1".into(),
            project_path: root,
        }
    }
    async fn run(&self, request: SandboxSpawnRequest) -> Ended {
        let stdout = join(&[&request.attempt_dir, "stdout.log"]);
        let handle = self.runner.spawn(request).await.unwrap();
        let exit = self.runner.wait(&handle, wait_opts(AbortSignal::never(), 30_000)).await.unwrap();
        Ended { exit, handle, stdout: rt::fs::read_file_to_string(&stdout).await.unwrap_or_default() }
    }
    async fn code(&self, source: &str, input: Value) -> Ended {
        self.run(SandboxSpawnRequest { input: input.as_object().cloned(), ..self.request(SandboxKind::Code, source) }).await
    }
}
fn wait_opts(signal: AbortSignal, deadline_ms: i64) -> SandboxWaitOptions {
    SandboxWaitOptions { deadline_at: Date::from_ms(rt::time::now_ms() + deadline_ms), signal, on_logs: None }
}

/// A descriptor that is readable once that process ended; none for one that is gone.
#[cfg(target_os = "linux")]
fn exit_of(pid: i64) -> Option<OwnedFd> {
    // SAFETY: the call only takes numbers, and the descriptor it answers is ours alone.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    if fd < 0 {
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
        return None;
    }
    Some(unsafe { OwnedFd::from_raw_fd(fd as i32) })
}
#[cfg(target_os = "macos")]
fn exit_of(pid: i64) -> Option<OwnedFd> {
    // SAFETY: the queue is ours alone, and the one event lives through the call.
    unsafe {
        let queue = OwnedFd::from_raw_fd(libc::kqueue());
        let flags = libc::EV_ADD | libc::EV_ONESHOT;
        let end = libc::kevent { ident: pid as usize, filter: libc::EVFILT_PROC, flags, fflags: libc::NOTE_EXIT, data: 0, udata: std::ptr::null_mut() };
        if libc::kevent(queue.as_raw_fd(), &raw const end, 1, std::ptr::null_mut(), 0, std::ptr::null()) < 0 {
            assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
            return None;
        }
        Some(queue)
    }
}
/// Waits until that runner's process ended.
async fn runner_exited(handle: &SandboxHandle) {
    let Some(fd) = exit_of(handle.pid) else { return };
    // Another process may have the pid by now.
    if read_starttime(handle.pid) == handle.starttime {
        // SAFETY: the descriptor lives in the `AsyncFd` until both are dropped.
        let ended = unsafe { AsyncFd::register_with_interest(fd, Interest::READABLE) }.unwrap();
        // Readable once the process ended.
        drop(ended.readable().await.unwrap());
    }
}
/// Waits until that file is there.
async fn file_there(path: &str) {
    wait_for_file_state(path, || async { Ok(rt::fs::sync::exists(path)) }, |there| *there).await.unwrap();
}
/// The code's failure: its message and stack.
#[track_caller]
fn failure(exit: &SandboxExitDetail) -> (&str, &str) {
    match &exit.result {
        Some(SandboxResult::Error { message, stack }) => (message, stack.as_deref().unwrap_or_default()),
        other => panic!("no failure: {other:?}"),
    }
}
fn returned(value: Value) -> Option<SandboxResult> {
    Some(SandboxResult::Ok { value })
}

// Code blocks

/// "an async module returns its result and logs, then exits despite an open handle"
#[rt::test]
async fn an_async_module_returns_its_result_and_logs_then_exits_despite_an_open_handle() {
    let sandbox = Sandbox::new();
    let source = "const multiplier = await Promise.resolve(2); export default async ({ input, nodes, run, log }) => { setInterval(() => {}, 1000); log('hello', input.n); console.log('plain'); return { doubled: input.n * multiplier, fromNode: nodes.A.output, run: run.id }; }";
    let input = json!({ "input": { "n": 21 }, "nodes": { "A": { "output": "a-out", "status": "succeeded" } }, "run": { "id": "run-1" } });
    let Ended { exit, handle, stdout } = sandbox.code(source, input).await;
    assert_eq!(exit.code, Some(0), "the code host exits 0");
    assert_eq!(exit.result, returned(json!({ "doubled": 42, "fromNode": "a-out", "run": "run-1" })), "the return value is the result");
    assert_eq!(stdout, "hello 21\nplain\n", "log() and console.log both go to stdout.log");
    assert_eq!(exit.stdout_bytes, stdout.len() as i64, "stdout_bytes counts the log");
    assert!(!rt::fs::sync::exists(&join(&[&handle.attempt_dir, "input.json"])), "input.json is gone once the attempt ends");
    runner_exited(&handle).await;
}

/// "undefined returns as null"
#[rt::test]
async fn undefined_returns_as_null() {
    let ended = Sandbox::new().code("export default () => {}", json!({})).await;
    assert_eq!(ended.exit.result, returned(Value::Null), "undefined is stored as null");
}

/// "a throw is a failure with message and stack"
#[rt::test]
async fn a_throw_is_a_failure_with_message_and_stack() {
    let ended = Sandbox::new().code("export default () => { throw new Error('boom'); }", json!({})).await;
    assert_eq!(ended.exit.code, Some(1), "a failing block exits non-zero");
    let (message, stack) = failure(&ended.exit);
    assert_eq!(message, "boom", "the error's message is kept");
    assert_match!(*stack, "boom");
}

/// "stop() ends the run as stopped, with its reason, even from a promise chain"
#[rt::test]
async fn stop_ends_the_run_as_stopped_with_its_reason() {
    let source = "export default async ({ stop, log }) => { await Promise.resolve(); try { stop('nothing to do'); } catch { log('caught'); } finally { log('continued'); } return 'not reached'; }";
    let Ended { exit, stdout, .. } = Sandbox::new().code(source, json!({})).await;
    assert_eq!(exit.result, Some(SandboxResult::Stop { reason: Some("nothing to do".into()) }), "stop() records its reason");
    assert_eq!(exit.code, Some(0), "a stop is not a crash");
    assert_eq!(stdout, "", "stop() exits before catch or finally can continue the block");
}

/// "require resolves the project's own node_modules"
#[rt::test]
async fn require_resolves_the_projects_own_node_modules() {
    let sandbox = Sandbox::new();
    let package = json!({ "name": "fake-pkg", "version": "1.0.0", "main": "index.js" });
    sandbox.root.write("project-with-deps/node_modules/fake-pkg/package.json", package.to_string());
    sandbox.root.write("project-with-deps/node_modules/fake-pkg/index.js", "module.exports = { answer: 42 };\n");
    let project = sandbox.root.join("project-with-deps");
    let request = sandbox.request(SandboxKind::Code, "export default ({ require }) => require('fake-pkg').answer");
    let request = SandboxSpawnRequest { project_path: project.clone(), cwd: project, input: Some(Default::default()), ..request };
    assert_eq!(sandbox.run(request).await.exit.result, returned(json!(42)), "the package came from <project>/node_modules");
}

/// "a non-serializable return is an error"
#[rt::test]
async fn a_non_serializable_return_is_an_error() {
    let ended = Sandbox::new().code("export default () => ({ big: 10n })", json!({})).await;
    assert_match!(*failure(&ended.exit).0, "JSON-serializable");
}

/// "a return over maxOutputBytes is an error"
#[rt::test]
async fn a_return_over_max_output_bytes_is_an_error() {
    let ended = Sandbox::new().code("export default () => 'x'.repeat(16 * 1024 * 1024)", json!({})).await;
    assert_match!(*failure(&ended.exit).0, "bytes.*limit.*16777216", "i");
}

/// "a default export that is not a function is a clear error"
#[rt::test]
async fn a_default_export_that_is_not_a_function_is_a_clear_error() {
    let ended = Sandbox::new().code("export const x = 1;", json!({})).await;
    assert_match!(*failure(&ended.exit).0, "no default export", "i");
}

/// "a syntax error is a failure"
#[rt::test]
async fn a_syntax_error_is_a_failure() {
    let ended = Sandbox::new().code("export default () => {", json!({})).await;
    assert_match!(*failure(&ended.exit).1, "^SyntaxError:");
}

// Shell blocks

/// "sh works too, and the cwd is the request's"
#[rt::test]
async fn sh_works_too_and_the_cwd_is_the_requests() {
    let sandbox = Sandbox::new();
    let ended = sandbox.run(SandboxSpawnRequest { shell: Some(ShellKind::Sh), ..sandbox.request(SandboxKind::Shell, "pwd") }).await;
    assert_eq!(ended.exit.code, Some(0), "sh ran the script");
    assert_eq!(ended.stdout.trim(), sandbox.root.path(), "the work runs in the request's cwd");
}

/// "each stream is capped with one notice line"
#[rt::test]
async fn each_stream_is_capped_with_one_notice_line() {
    let sandbox = Sandbox::new();
    let request = sandbox.request(SandboxKind::Shell, r"head -c 52429824 /dev/zero | tr '\0' 'a'; echo tail >&2");
    let Ended { exit, stdout, .. } = sandbox.run(request).await;
    assert!(stdout.len() > 50 * MIB && stdout.as_bytes()[..50 * MIB].iter().all(|byte| *byte == b'a'), "the specified first 50 MiB are kept");
    let notice = stdout[50 * MIB..].trim();
    assert!(!notice.is_empty(), "truncation is reported");
    assert_eq!(notice.split('\n').count(), 1, "exactly one notice");
    assert_eq!(exit.stdout_capped, Some(true), "exit.json says stdout was capped");
    assert_eq!(exit.stdout_bytes, stdout.len() as i64, "stdout_bytes is what the file holds");
    assert_eq!(exit.stderr_capped, None, "stderr was not capped");
}

/// "the environment is built, never inherited"
#[rt::test]
async fn the_environment_is_built_never_inherited() {
    let sandbox = Sandbox::new();
    // The environment is this test thread's own.
    env::set("ORQUESTER_HTTP_PASSWORD", "hunter2-do-not-leak");
    let given = [("FOO", "bar"), (AGENT_LAUNCH_ENV_VAR, "spoofed"), ("ORQUESTER_WORKFLOW_RUN_ID", "spoofed")];
    let given = given.map(|(name, value)| (name.to_owned(), value.to_owned())).into();
    let stdout = sandbox.run(SandboxSpawnRequest { env: given, ..sandbox.request(SandboxKind::Shell, "env") }).await.stdout;
    let env: IndexMap<&str, &str> = stdout.split('\n').filter_map(|line| line.split_once('=')).collect();
    assert!(!stdout.contains("hunter2-do-not-leak"), "a daemon credential never reaches the child");
    assert_eq!(env.get("ORQUESTER_HTTP_PASSWORD"), None, "not even the name");
    assert_match!(**env.get(AGENT_LAUNCH_ENV_VAR).unwrap_or(&""), "^[0-9a-f-]{36}$");
    assert_eq!(env.get("ORQUESTER_WORKFLOW_RUN_ID"), Some(&"run-1"), "the run id cannot be shadowed");
    assert_eq!(env.get("ORQUESTER_WORKFLOW_ID"), Some(&"wf-1"), "the workflow id is set");
    assert_eq!(env.get("FOO"), Some(&"bar"), "the block's env is applied");
    assert_eq!(env.get("TERM"), Some(&"dumb"), "TERM is dumb");
    for name in ["PATH", "HOME", "TMPDIR"] {
        assert!(env.get(name).is_some_and(|value| !value.is_empty()), "{name} is set");
    }
}

/// "an invalid env name refuses the spawn"
#[rt::test]
async fn an_invalid_env_name_refuses_the_spawn() {
    let sandbox = Sandbox::new();
    let env = IndexMap::from([("BAD-NAME".to_owned(), "x".to_owned())]);
    let refused = sandbox.runner.spawn(SandboxSpawnRequest { env, ..sandbox.request(SandboxKind::Shell, "true") }).await.unwrap_err();
    assert_match!(refused.to_string(), "Invalid environment variable name");
}

/// "a missing cwd refuses the spawn"
#[rt::test]
async fn a_missing_cwd_refuses_the_spawn() {
    let sandbox = Sandbox::new();
    let cwd = sandbox.root.join("does-not-exist");
    let refused = sandbox.runner.spawn(SandboxSpawnRequest { cwd, ..sandbox.request(SandboxKind::Shell, "true") }).await.unwrap_err();
    assert_eq!(refused.code(), Some("ENOENT"), "the runner cannot start in a directory that does not exist");
}

/// "a code block whose runner cannot start leaves no input.json"
#[rt::test]
async fn a_code_block_whose_runner_cannot_start_leaves_no_input() {
    let sandbox = Sandbox::new();
    let request = SandboxSpawnRequest {
        cwd: sandbox.root.join("does-not-exist"),
        input: json!({ "secrets": { "TOKEN": "x" } }).as_object().cloned(),
        ..sandbox.request(SandboxKind::Code, "export default () => 1")
    };
    let there = |name: &str| rt::fs::sync::exists(&join(&[&request.attempt_dir, name]));
    let refused = sandbox.runner.spawn(request.clone()).await.unwrap_err();
    assert_eq!(refused.code(), Some("ENOENT"));
    assert!(there("block.mjs"), "the attempt was laid out");
    assert!(!there("input.json"));
}

// Deadlines, cancels and restarts

/// "the runner enforces the deadline itself"
#[rt::test]
async fn the_runner_enforces_the_deadline_itself() {
    let sandbox = Sandbox::new();
    let handle = sandbox.runner.spawn(SandboxSpawnRequest { timeout_ms: 200.0, ..sandbox.request(SandboxKind::Shell, "sleep 30") }).await.unwrap();
    // wait()'s own backstop is far away: only the runner can end this in time.
    let exit = sandbox.runner.wait(&handle, wait_opts(AbortSignal::never(), 60_000)).await.unwrap();
    assert!(exit.timed_out, "exit.json says it timed out");
    assert_eq!(exit.cancelled, Some(false), "a timeout is not a cancel");
    assert_eq!(exit.signal.as_deref(), Some("SIGTERM"), "the work was ended by SIGTERM");
    assert_eq!(exit.interrupted, None, "the runner recorded it");
}

/// The wall clock, this many ms ahead: a machine that slept.
#[derive(Default)]
struct SleptClock(Cell<i64>);
impl Clock for SleptClock {
    fn now(&self) -> Date {
        Date::from_ms(rt::time::now_ms() + self.0.get())
    }
    fn set_timeout(&self, f: Box<dyn FnOnce()>, ms: i64) -> ClockTimer {
        rt::time::set_timeout(ms, f).into()
    }
}

/// "a runner that slept past its deadline is ended as a timeout, not as a cancel"
#[rt::test]
async fn a_runner_that_slept_past_its_deadline_is_ended_as_a_timeout() {
    let clock = Rc::new(SleptClock::default());
    let sandbox = Sandbox::with(SandboxRunnerOptions { clock: Some(clock.clone()), ..Default::default() });
    let handle = sandbox.runner.spawn(sandbox.request(SandboxKind::Shell, "sleep 30")).await.unwrap();
    clock.0.set(60_000);
    let exit = sandbox.runner.wait(&handle, wait_opts(AbortSignal::never(), 30_000)).await.unwrap();
    assert!(exit.timed_out);
    assert_eq!(exit.cancelled, Some(false));
    assert_eq!(exit.interrupted, None, "the runner recorded its end");
}

/// "a work that ignores SIGTERM is SIGKILLed after the grace"
#[rt::test]
async fn a_work_that_ignores_sigterm_is_sigkilled_after_the_grace() {
    let sandbox = Sandbox::new();
    let ready = sandbox.root.join("attempt-1/trap-installed");
    let source = format!("trap '' TERM; touch {ready:?}; exec tail -f /dev/null");
    let handle = sandbox.runner.spawn(sandbox.request(SandboxKind::Shell, &source)).await.unwrap();
    file_there(&ready).await;
    let controller = AbortController::new();
    let waiting = sandbox.runner.wait(&handle, wait_opts(controller.signal(), 30_000));
    controller.abort();
    let exit = waiting.await.unwrap();
    assert_eq!(exit.cancelled, Some(true), "cancelled");
    assert_eq!(exit.signal.as_deref(), Some("SIGKILL"), "the grace ran out and SIGKILL ended it");
}

/// "a cancel kills the whole group, grandchildren included"
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn a_cancel_kills_the_whole_group_grandchildren_included() {
    let sandbox = Sandbox::new();
    let pid_file = sandbox.root.join("attempt-1/grandchild.pid");
    let source = format!("sleep 60 & echo $! > {pid_file:?}; wait");
    let handle = sandbox.runner.spawn(sandbox.request(SandboxKind::Shell, &source)).await.unwrap();
    assert!(sandbox.runner.is_alive(&handle), "the runner is alive while the work runs");
    let read = || async { Ok(rt::fs::read_file_to_string(&pid_file).await.unwrap_or_default()) };
    let pid = wait_for_file_state(&pid_file, read, |text: &String| rt::re!(r"^\d+\s*$").test(text)).await.unwrap();
    let grandchild: i64 = pid.trim().parse().unwrap();
    let grandchild_start = read_starttime(grandchild);
    assert!(grandchild_start > 0, "the grandchild is running");

    let controller = AbortController::new();
    let (runner, waited, opts) = (sandbox.runner.clone(), handle.clone(), wait_opts(controller.signal(), 30_000));
    let waiting = rt::spawn(async move { runner.wait(&waited, opts).await });
    controller.abort();
    let exit = waiting.await.unwrap();
    assert_eq!(exit.cancelled, Some(true), "exit.json records the cancel");
    assert!(!exit.timed_out, "a cancel is not a timeout");
    // exit.json is written just before the runner exits.
    runner_exited(&handle).await;
    assert!(!is_same_process_alive(grandchild, grandchild_start), "the grandchild is gone when the runner exits");
}

/// "a background process that ignores SIGTERM does not outlive the attempt, though it holds no pipe"
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn a_background_process_that_ignores_sigterm_does_not_outlive_the_attempt() {
    let sandbox = Sandbox::new();
    let (pid_file, fifo) = (sandbox.root.join("attempt-1/background.pid"), sandbox.root.join("attempt-1/trap-installed"));
    let source = format!(
        "mkfifo {fifo:?}; (trap '' TERM; echo ready > {fifo:?}; exec sleep 60) >/dev/null 2>&1 & echo $! > {pid_file:?}; read -r _ < {fifo:?}"
    );
    let handle = sandbox.runner.spawn(sandbox.request(SandboxKind::Shell, &source)).await.unwrap();
    let read = || async { Ok(rt::fs::read_file_to_string(&pid_file).await.unwrap_or_default()) };
    let pid = wait_for_file_state(&pid_file, read, |text: &String| rt::re!(r"^\d+\s*$").test(text)).await.unwrap();
    let background: i64 = pid.trim().parse().unwrap();
    let background_start = read_starttime(background);
    assert!(background_start > 0, "the background process is running");
    let exit = sandbox.runner.wait(&handle, wait_opts(AbortSignal::never(), 30_000)).await.unwrap();
    assert_eq!(exit.code, Some(0), "the script itself ended well");
    assert_eq!(exit.cancelled, Some(false));
    let outlived = is_same_process_alive(background, background_start);
    if outlived {
        // SAFETY: the call only takes numbers.
        unsafe { libc::kill(background as libc::pid_t, libc::SIGKILL) };
    }
    assert!(!outlived, "SIGKILLed before exit.json was written");
}

/// "kill() ends a running attempt"
#[rt::test]
async fn kill_ends_a_running_attempt() {
    let sandbox = Sandbox::new();
    let request = sandbox.request(SandboxKind::Code, "export default () => new Promise(() => { setInterval(() => {}, 1000); });");
    let handle = sandbox.runner.spawn(request).await.unwrap();
    sandbox.runner.kill(&handle).await.unwrap();
    assert!(!sandbox.runner.is_alive(&handle), "kill() returns once the runner is gone");
    let exit = sandbox.runner.read_exit(&handle.attempt_dir).await.unwrap().expect("the runner still recorded its exit");
    assert_eq!(exit.cancelled, Some(true), "as a cancel");
    assert_eq!(exit.result, None, "the code never produced a result");
}

/// The wall clock, until a test takes the time in hand (TS's `mock.timers.enable` mid-test).
#[derive(Default)]
struct SwitchClock(RefCell<Option<Rc<ManualClock>>>);
impl SwitchClock {
    fn take_over(&self) -> Rc<ManualClock> {
        let manual = ManualClock::starting_at(&Date::now().to_iso_string().unwrap());
        self.0.replace(Some(manual.clone()));
        manual
    }
}
impl Clock for SwitchClock {
    fn now(&self) -> Date {
        self.0.borrow().clone().map_or_else(Date::now, |manual| manual.now())
    }
    fn set_timeout(&self, f: Box<dyn FnOnce()>, ms: i64) -> ClockTimer {
        match self.0.borrow().clone() {
            Some(manual) => manual.set_timeout(f, ms),
            None => rt::time::set_timeout(ms, f).into(),
        }
    }
}

/// Kills these groups when the test ends, however it does.
#[derive(Default)]
struct KillAtEnd(RefCell<Vec<(i64, i64)>>);
impl Drop for KillAtEnd {
    fn drop(&mut self) {
        for (pid, starttime) in self.0.take() {
            signal_group_if_ours(pid, starttime, SIGKILL);
        }
    }
}

/// "a runner killed outright reads as interrupted, and its work is ended"
#[rt::test]
async fn a_runner_killed_outright_reads_as_interrupted_and_its_work_is_ended() {
    let clock = Rc::new(SwitchClock::default());
    let sandbox = Sandbox::with(SandboxRunnerOptions { clock: Some(clock.clone()), ..Default::default() });
    let leftovers = KillAtEnd::default();
    let server = net::create_server(Default::default(), |_| {});
    server.listen((0, "127.0.0.1")).await.unwrap();
    let connected = Deferred::new();
    let first = connected.clone();
    server.once_connection(move |socket| _ = first.resolve(socket.clone()));
    let source = format!(r#"node -e 'require("node:net").connect({}, "127.0.0.1");'"#, server.port());
    let handle = sandbox.runner.spawn(sandbox.request(SandboxKind::Shell, &source)).await.unwrap();
    leftovers.0.borrow_mut().push((handle.pid, handle.starttime));
    let socket = connected.promise().await;
    // Read, so that its end is seen.
    socket.resume();
    let child_file = join(&[&handle.attempt_dir, "child.json"]);
    file_there(&child_file).await;
    let child = rt::json::parse(&rt::fs::read_file_to_string(&child_file).await.unwrap()).unwrap();
    let (pid, starttime) = (child["pid"].as_i64().unwrap(), child["starttime"].as_i64().unwrap());
    leftovers.0.borrow_mut().push((pid, starttime));
    assert!(is_same_process_alive(pid, starttime), "the work is running before the runner dies");
    rt::process::kill(handle.pid, SIGKILL).unwrap();
    runner_exited(&handle).await;
    // The live work and its SIGTERM remain real. Once it is gone, advance only the host's 5 s escalation grace; the SIGTERM-resistant case keeps
    // real time.
    let time = clock.take_over();
    let gone = Deferred::new();
    let closed = gone.clone();
    socket.once_close(move || _ = closed.resolve(()));
    let (runner, waited) = (sandbox.runner.clone(), handle.clone());
    let waiting = rt::spawn(async move { runner.wait(&waited, wait_opts(AbortSignal::never(), 30_000)).await });
    gone.promise().await;

    time.advance_sync(5_000);
    let exit = waiting.await.unwrap();
    assert_eq!(exit.interrupted, Some(true), "no exit.json: interrupted");
    assert_eq!(exit.code, None, "no exit code");
    assert_eq!(exit.signal.as_deref(), Some("SIGKILL"), "reported as killed");
    server.close().await.unwrap();
}

/// "a restarted daemon adopts a running attempt and reads its exit"
#[rt::test]
async fn a_restarted_daemon_adopts_a_running_attempt_and_reads_its_exit() {
    let sandbox = Sandbox::new();
    let go = sandbox.root.join("attempt-1/go");
    let script = r#"node -e 'const fs = require("node:fs"); const file = process.argv[1]; const done = () => { if (fs.existsSync(file)) { console.log("finished"); process.exit(4); } }; fs.watch(require("node:path").dirname(file), done); done();'"#;
    let handle = sandbox.runner.spawn(sandbox.request(SandboxKind::Shell, &format!("{script} {go:?}"))).await.unwrap();
    // What run.json would persist; a new runner instance knows nothing else.
    let stored = rt::fs::read_file_to_string(&join(&[&dirname(&go), "handle.json"])).await.unwrap();
    let persisted: SandboxHandle = rt::json::parse_as(&stored).unwrap();
    assert_eq!(persisted, handle, "handle.json holds the handle");
    let adopter = create_sandbox_runner(SandboxRunnerOptions::default());
    assert!(adopter.is_alive(&persisted), "the adopted runner is alive (pid + starttime)");
    let sizes: Rc<RefCell<Vec<(i64, i64)>>> = Rc::default();
    let seen = sizes.clone();
    let opts = SandboxWaitOptions { on_logs: Some(Rc::new(move |stdout, stderr| seen.borrow_mut().push((stdout, stderr)))), ..wait_opts(AbortSignal::never(), 30_000) };
    let waited = persisted.clone();
    let waiting = rt::spawn(async move { adopter.wait(&waited, opts).await });
    rt::fs::write_file(&go, "").await.unwrap();
    let exit = waiting.await.unwrap();
    assert_eq!(exit.code, Some(4), "the exit code came from exit.json");
    // exit.json is written just before the runner exits.
    runner_exited(&persisted).await;
    assert_eq!(sizes.borrow().last(), Some(&(9, 0)), "on_logs reported the final sizes");
}

/// "isAlive refuses a recycled pid (starttime mismatch)"
#[rt::test]
#[cfg_attr(target_os = "macos", ignore = "reads /proc")]
async fn is_alive_refuses_a_recycled_pid() {
    let sandbox = Sandbox::new();
    let pid = rt::process::pid() as i64;
    let own = SandboxHandle { pid, starttime: read_starttime(pid), attempt_dir: sandbox.root.path().to_owned() };
    assert!(sandbox.runner.is_alive(&own), "our own pid and starttime match");
    assert!(!sandbox.runner.is_alive(&SandboxHandle { starttime: own.starttime + 1, ..own }), "another starttime is another process");
}
