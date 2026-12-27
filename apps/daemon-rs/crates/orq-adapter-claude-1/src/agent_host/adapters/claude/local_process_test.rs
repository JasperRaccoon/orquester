//! Port of apps/daemon/src/agent-host/adapters/claude/local-process.test.ts
//!
//! The local Claude spawner: its `exit` reaches the SDK only once the CLI's stderr is drained into the session's capture, at most
//! `EXIT_AFTER_STDERR_MS` after the exit, as the SDK's own spawner does, so the CLI's last fatal line is never lost to the stream's end.
use super::*;
use rt::abort::AbortController;
use rt::process::{ChildParts, SIGKILL, SpawnSyncOptions, exec_file_sync};
use rt::promise::Deferred;
use rt::stream::PassThrough;
use rt::testing::temp_dir;

type Exit = (Option<i64>, Option<Signal>);

fn options(args: &[&str], env: Env, cwd: Option<&str>) -> SpawnOptions {
    SpawnOptions {
        command: "/bin/sh".to_owned(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        cwd: cwd.map(str::to_owned),
        env,
        signal: AbortController::new().signal(),
    }
}

/// Kills the child's group when the test ends, however it ends.
struct KillGroup(i64);
impl Drop for KillGroup {
    fn drop(&mut self) {
        if let Err(error) = process::kill(-self.0, SIGKILL)
            && !std::thread::panicking()
        {
            assert_eq!(error.code(), Some("ESRCH"));
        }
    }
}

/// "reports the exit only after stderr written past it has reached the capture"
///
/// The cap never races this drain: the paused clock moves only while nothing runs, and the test keeps running until the exit came.
#[rt::test(paused)]
async fn reports_the_exit_only_after_late_stderr_reached_the_capture() {
    let root = temp_dir("orq-claude-stderr-");
    let fifo = root.join("release");
    exec_file_sync("mkfifo", &[&fifo], SpawnSyncOptions::default()).unwrap();
    let captured = Rc::new(RefCell::new(String::new()));
    let capture = captured.clone();
    let spawner = claude_lifeline_spawner(Rc::new(move |data| capture.borrow_mut().push_str(data))).unwrap();
    // The inherited writer waits on a pipe until the actual CLI process has exited.
    let script = "(read release < \"$1\"; echo 'fatal: late line' >&2) & exit 3";
    let env = Env::from([("PATH".to_owned(), rt::env::get("PATH").unwrap_or_else(|| "/usr/bin:/bin".to_owned()))]);
    let child = spawner(options(&["-c", script, "sh", &fifo], env, None)).unwrap();
    let _kill = KillGroup(child.pid().unwrap());
    let reported: Rc<RefCell<Option<(Exit, String)>>> = Rc::default();
    let report = reported.clone();
    child.on_exit(Box::new(move |code, signal| *report.borrow_mut() = Some(((code, signal), captured.borrow().clone()))));
    // `exit_code` is the SDK's public process state; its `exit` event intentionally waits for stderr.
    while child.exit_code().is_none() {
        rt::promise::tick().await;
    }
    assert!(reported.borrow().is_none(), "the open stderr defers the exit");
    rt::fs::sync::write_file(&fifo, "release\n").unwrap();
    while reported.borrow().is_none() {
        rt::promise::tick().await;
    }
    let (exit, at_exit) = reported.take().unwrap();
    assert_eq!(exit, (Some(3), None));
    assert_eq!(child.exit_code(), Some(3));
    assert!(at_exit.contains("fatal: late line"), "{at_exit:?}");
}

/// "does not wait past the cap for a stderr something else keeps open"
#[rt::test(paused)]
async fn does_not_wait_past_the_cap_for_a_stderr_something_else_keeps_open() {
    let stderr = PassThrough::new();
    let native = ChildProcess::from_parts(ChildParts {
        stdin: Some(Writable::null()),
        stdout: Some(Readable::manual()),
        stderr: Some(stderr.as_readable().clone()),
        ..Default::default()
    });
    let child = ClaudeLocalProcess::new(native.clone());
    let reported: Rc<Cell<Option<Exit>>> = Rc::default();
    let report = reported.clone();
    child.on_exit(Box::new(move |code, signal| report.set(Some((code, signal)))));
    native.emit_exit(Some(0), None);
    assert_eq!(reported.get(), None, "the open stderr defers the exit");
    rt::time::advance(EXIT_AFTER_STDERR_MS as u64).await;
    assert_eq!(reported.get(), Some((Some(0), None)));
    assert!(!stderr.destroyed(), "the cap releases the exit while stderr stays open");
}

/// "a spawn error reaches the SDK's error listener and no exit is invented"
#[rt::test]
async fn a_spawn_error_reaches_the_error_listener_and_no_exit_is_invented() {
    let spawner = claude_lifeline_spawner(Rc::new(|_| {})).unwrap();
    let child = spawner(options(&["-c", "exit 0"], Env::new(), Some("/nonexistent-dir"))).unwrap();
    let exited = Rc::new(Cell::new(false));
    let exit = exited.clone();
    child.on_exit(Box::new(move |_, _| exit.set(true)));
    let failed: Deferred<Error> = Deferred::new();
    let error = failed.promise();
    child.on_error(Box::new(move |error| {
        failed.resolve(error.clone());
    }));
    assert_eq!(error.await.code(), Some("ENOENT"));
    assert!(!exited.get(), "a spawn failure reports only its error");
}
