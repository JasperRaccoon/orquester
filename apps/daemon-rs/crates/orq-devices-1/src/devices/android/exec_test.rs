//! Rust only: `exec.ts` has no test of its own; its timeout, lines and exit codes are what callers build on.
use super::*;
use std::cell::RefCell;

async fn sh(script: &str, options: ExecOptions) -> ExecResult {
    exec_file("/bin/sh", &["-c".into(), script.into()], options).await.unwrap()
}

#[rt::test]
async fn output_lines_input_and_exit_codes() {
    let lines: Rc<RefCell<Vec<String>>> = Rc::default();
    let seen = lines.clone();
    let on_line: Rc<dyn Fn(&str)> = Rc::new(move |line| seen.borrow_mut().push(line.into()));
    let result = sh("cat; printf '10%%\\r 20%% \\n\\nrest'; exit 3", ExecOptions { input: Some("typed\n".into()), on_line: Some(on_line), ..Default::default() }).await;
    assert_eq!((result.exit_code, result.stdout.as_str(), result.timed_out), (3, "typed\n10%\r 20% \n\nrest", false));
    assert_eq!(*lines.borrow(), ["typed", "10%", "20%", "rest"]);
    assert_eq!(last_line(&result), "rest");
    let missing = exec_file("/nonexistent/tool", &[], ExecOptions::default()).await.unwrap();
    assert_eq!((missing.exit_code, missing.stderr.as_str()), (-1, "spawn /nonexistent/tool ENOENT"));
}

#[rt::test]
async fn a_timeout_and_an_abort_terminate_it() {
    let slow = sh("exec sleep 30", ExecOptions { timeout_ms: Some(20), ..Default::default() }).await;
    assert_eq!((slow.exit_code, slow.timed_out), (143, true));
    let abort = rt::abort::AbortController::new();
    let running = rt::spawn({
        let signal = Some(abort.signal());
        async move { sh("exec sleep 30", ExecOptions { signal, ..Default::default() }).await }
    });
    abort.abort();
    assert_eq!((running.await.exit_code, abort.signal().aborted()), (143, true));
    let refused = sh("echo ran", ExecOptions { signal: Some(abort.signal()), ..Default::default() }).await;
    assert_eq!((refused.exit_code, refused.stdout.as_str(), refused.stderr.as_str()), (-1, "", "aborted"));
}
