//! cli.ts has no test in TS; these pin what systemd sees: the signals, the 3 s backstop, the exit codes.
// `SIGNALS` is held for the whole test; every test has its own thread and event loop.
#![allow(clippy::await_holding_lock)]
use super::*;
use rt::Error;
use rt::process::{kill, pid};
use std::cell::RefCell;

fn daemon(stop: impl Fn() -> rt::LocalBoxFuture<'static, Result<()>> + 'static) -> RunningDaemon {
    RunningDaemon { daemon_id: "d".into(), socket_path: "/x/daemon.sock".into(), workspaces_dir: "/x/workspaces".into(), stop: Rc::new(stop) }
}

/// Signals are the process's: the tests that raise one, and wait for it, take turns.
static SIGNALS: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// a second signal does not stop twice; the exit waits for the stop
#[rt::test]
async fn a_signal_stops_the_daemon_once_then_exits_0() {
    let _turn = SIGNALS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let (stopped, called, log) = (Deferred::<()>::new(), Deferred::<()>::new(), Rc::new(RefCell::new(Vec::new())));
    let running = {
        let (stopped, called, log) = (stopped.clone(), called.clone(), log.clone());
        daemon(move || {
            log.borrow_mut().push("stop");
            called.resolve(());
            let (stopped, log) = (stopped.promise(), log.clone());
            Box::pin(async move {
                stopped.await;
                log.borrow_mut().push("stopped");
                Ok(())
            })
        })
    };
    let code = rt::spawn(async move { exit_code_of(run_daemon(async { Ok(running) }).await) });
    let again = Deferred::<()>::new();
    let seen = again.clone();
    // After run_daemon's own listener for the signal, so it saw the signal too.
    on_signal(SIGINT, move |_| {
        seen.resolve(());
    })
    .unwrap();
    kill(pid(), SIGTERM).unwrap();
    called.promise().await;
    kill(pid(), SIGINT).unwrap();
    again.promise().await;
    assert!(!code.is_settled());
    stopped.resolve(());
    assert_eq!(code.await, 0);
    assert_eq!(*log.borrow(), ["stop", "stopped"]);
}

/// `finally`: a stop that fails exits 0
#[rt::test]
async fn a_failed_stop_exits_0() {
    let _turn = SIGNALS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let running = daemon(|| Box::pin(async { Err(Error::new("the socket would not close")) }));
    let code = rt::spawn(async move { exit_code_of(run_daemon(async { Ok(running) }).await) });
    kill(pid(), SIGINT).unwrap();
    assert_eq!(code.await, 0);
}

/// a stop that hangs is cut off after 3 s
#[rt::test(paused)]
async fn a_stop_that_hangs_is_cut_off_after_3_s() {
    let _turn = SIGNALS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let since = Rc::new(Cell::new(None));
    let began = since.clone();
    let running = daemon(move || {
        began.set(Some(time::monotonic_ms()));
        Box::pin(std::future::pending())
    });
    let code = rt::spawn(async move { exit_code_of(run_daemon(async { Ok(running) }).await) });
    kill(pid(), SIGTERM).unwrap();
    assert_eq!(code.await, 0);
    let waited = time::monotonic_ms() - since.get().unwrap();
    assert!((3000.0..3010.0).contains(&waited), "waited {waited} ms");
}

/// a daemon that fails to start exits 1
#[rt::test]
async fn a_daemon_that_fails_to_start_exits_1() {
    assert_eq!(exit_code_of(run_daemon(async { Err(Error::new("no password")) }).await), 1);
}
