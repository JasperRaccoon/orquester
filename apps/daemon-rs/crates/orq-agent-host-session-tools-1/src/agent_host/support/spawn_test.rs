//! Port of apps/daemon/src/agent-host/support/spawn.test.ts
use super::*;
use std::cell::RefCell;

fn child(script: &str, kill_grace_ms: Option<i64>) -> Rc<ProviderChild> {
    spawn_provider_child(SpawnProviderChildOptions {
        command: process::node_path(),
        args: vec!["-e".into(), script.into()],
        env: Env::from([("PATH".into(), "/usr/bin:/bin".into()), ("HOME".into(), "/tmp".into())]),
        cwd: process::cwd().unwrap(),
        kill_grace_ms,
    })
    .unwrap()
}

fn collect(stream: &Readable) -> Rc<RefCell<Vec<u8>>> {
    let bytes: Rc<RefCell<Vec<u8>>> = Rc::default();
    let into = bytes.clone();
    stream.on_data(move |chunk| into.borrow_mut().extend_from_slice(chunk));
    bytes
}

/// records the pid and resolves with the exit code
#[rt::test]
async fn records_the_pid_and_resolves_with_the_exit_code() {
    let proc = child("process.exit(3)", None);
    assert!(proc.pid.unwrap() > 0);
    let reason = proc.exited.clone().await;
    assert_eq!(reason, ChildExitReason::Exit { code: 3 });
    assert!(proc.has_exited());
    assert_eq!(proc.exit_reason(), Some(reason));
}

/// stderr is piped, not discarded
#[rt::test]
async fn stderr_is_piped() {
    let proc = child("process.stderr.write('boom\\n'); process.exit(1)", None);
    let output = collect(&proc.stderr);
    proc.exited.clone().await;
    assert_eq!(*output.borrow(), b"boom\n");
}

/// a write the child no longer reads is not an uncaught error
#[rt::test]
async fn a_write_the_child_no_longer_reads_is_not_uncaught() {
    let uncaught: Rc<RefCell<Vec<String>>> = Rc::default();
    let into = uncaught.clone();
    let _listening = rt::tick::on_uncaught(move |error| into.borrow_mut().push(error.message().to_owned()));
    let proc = child("require('fs').closeSync(0); process.stdout.write('up'); setInterval(() => {}, 1000)", None);
    let closed = Deferred::new();
    let done = closed.clone();
    proc.stdin.once_close(move || { done.resolve(()); });
    proc.stdout.once_data().await.unwrap();
    proc.stdin.write("{}\n");
    closed.promise().await;
    let error = proc.stdin.errored().expect("the write failed");
    assert!(matches!(error.code(), Some("EPIPE" | "ECONNRESET")), "{error}");
    proc.kill().await;
    assert_eq!(*uncaught.borrow(), Vec::<String>::new());
}

/// the child runs at a lower CPU priority than the host
#[rt::test]
async fn the_child_runs_at_a_lower_cpu_priority() {
    let proc = child("process.stdout.write(String(require('node:os').getPriority()))", None);
    let output = collect(&proc.stdout);
    assert_eq!(proc.exited.clone().await, ChildExitReason::Exit { code: 0 });
    // Relative to whatever this runner itself was started at; 19 is the floor.
    let parent = rt::os::get_priority(0).unwrap();
    let own: i64 = String::from_utf8_lossy(&output.borrow()).parse().unwrap();
    assert!(own > parent || (parent == 19 && own == 19), "{own} beside {parent}");
}

/// kill escalates SIGTERM to SIGKILL past the grace deadline
#[rt::test]
async fn kill_escalates_past_the_grace_deadline() {
    // Ignores SIGTERM and keeps an interval alive, so only SIGKILL ends it.
    let proc = child("process.on('SIGTERM', () => {}); setInterval(() => {}, 1000); process.stdout.write('up')", Some(150));
    proc.stdout.once_data().await.unwrap();

    let reason = proc.kill().await;
    assert_eq!(reason.kind(), "signal");
    assert_eq!(reason.signal(), Some(SIGKILL));
}

/// kill is idempotent and safe after the child is already gone
#[rt::test]
async fn kill_is_idempotent_after_the_child_is_gone() {
    let proc = child("process.exit(0)", None);
    proc.exited.clone().await;
    let a = proc.kill().await;
    let b = proc.kill().await;
    assert_eq!(a, b);
    assert_eq!(a, ChildExitReason::Exit { code: 0 });
}

/// exitOutcome follows the rule
#[test]
fn exit_outcome_follows_the_rule() {
    let zero = ChildExitReason::Exit { code: 0 };
    let non_zero = ChildExitReason::Exit { code: 2 };

    assert_eq!(exit_outcome(&zero, false).status, RuntimeSessionState::Stopped);
    assert_eq!(exit_outcome(&zero, false).exit_kind, RuntimeSessionExitKind::Graceful);
    assert_eq!(exit_outcome(&non_zero, false).status, RuntimeSessionState::Error);
    assert_eq!(exit_outcome(&non_zero, false).exit_kind, RuntimeSessionExitKind::Error);
    // A host-initiated close is graceful whatever the code.
    assert_eq!(exit_outcome(&non_zero, true).exit_kind, RuntimeSessionExitKind::Graceful);
    assert_eq!(exit_outcome(&non_zero, true).status, RuntimeSessionState::Stopped);
}
