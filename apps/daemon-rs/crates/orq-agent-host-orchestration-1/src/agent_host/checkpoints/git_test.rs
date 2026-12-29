//! Port of apps/daemon/src/agent-host/checkpoints/git.test.ts
//!
//! The bounded git runner. The "git" here is a stand-in script, because what is under test is the bounding (env, exit handling, timeout,
//! output cap, transient retry), not git itself. The real thing is exercised end-to-end in `service_test.rs`.
use super::*;
use rt::abort::AbortController;
use rt::fs;
use rt::testing::{TempDir, temp_dir};

const FAKE: &str = r#"
import { appendFileSync, readFileSync, writeFileSync } from "node:fs";
const [mode, ...rest] = process.argv.slice(2);
if (mode === "env") {
  process.stdout.write(JSON.stringify(process.env));
} else if (mode === "exit") {
  if (rest[1]) process.stderr.write(rest[1]);
  process.exit(Number(rest[0]));
} else if (mode === "signal") {
  process.kill(process.pid, "SIGHUP");
} else if (mode === "spew") {
  process.stdout.write("x".repeat(Number(rest[0])));
} else if (mode === "hang") {
  process.stdout.write("ready\n");
  setInterval(() => {}, 1000);
} else if (mode === "stdin") {
  const chunks = [];
  process.stdin.on("data", (chunk) => chunks.push(chunk));
  process.stdin.on("end", () => process.stdout.write(Buffer.concat(chunks).toString("hex")));
} else if (mode === "flaky" || mode === "flaky-stream") {
  if (mode === "flaky-stream") process.stdout.write("record\0");
  let count = 0;
  try { count = Number(readFileSync(rest[0], "utf8")); } catch {}
  count += 1;
  writeFileSync(rest[0], String(count));
  if (count <= Number(rest[1])) {
    process.stderr.write("fatal: Unable to create '/repo/.git/index.lock': File exists.");
    process.exit(1);
  }
  process.stdout.write("recovered after " + count);
} else if (mode === "trace") {
  appendFileSync(rest[0], "start\n");
}
"#;

/// A directory whose `git` is [`FAKE`].
async fn fake_git() -> TempDir {
    let dir = temp_dir("orq-fakegit-");
    let source = dir.write("git.source", format!("#!{}\n{FAKE}", rt::process::node_path()));
    // Another process writes what is run: a child of a parallel test may hold a file this one wrote open, and an open one is "text file busy".
    let installed = std::process::Command::new("install").args(["-m", "700", &source, &dir.join("git")]).status().unwrap();
    assert!(installed.success());
    dir
}

fn runner_for(dir: &TempDir, env: &[(&str, &str)]) -> Rc<dyn GitRunner> {
    let mut git_env = Env::from([("PATH".to_owned(), format!("{}:/usr/bin:/bin", dir.path()))]);
    git_env.extend(env.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())));
    create_git_runner(GitRunnerOptions { git_env, ..Default::default() })
}

/// `{ operation: "test", cwd: process.cwd(), args }`
fn input(args: &[&str]) -> GitRunInput {
    GitRunInput {
        operation: "test".to_owned(),
        cwd: rt::process::cwd().unwrap(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        ..Default::default()
    }
}

fn exit_error(result: Result<GitRunResult>) -> (GitExitError, String) {
    let error = result.unwrap_err();
    (error.downcast_ref::<GitExitError>().expect("a GitExitError").clone(), error.message().to_owned())
}

struct Canary;
impl Drop for Canary {
    fn drop(&mut self) {
        rt::env::delete("ORQ_CHECKPOINT_CANARY");
    }
}

/// "the child env is exactly what was configured, plus the runner's defaults"
#[rt::test]
async fn the_child_env_is_what_was_configured_plus_the_defaults() {
    let dir = fake_git().await;
    rt::env::set("ORQ_CHECKPOINT_CANARY", "leaked");
    let _canary = Canary;

    let runner = runner_for(&dir, &[("HOME", "/tmp/home")]);
    let env = IndexMap::from([("GIT_INDEX_FILE".to_owned(), Some("/tmp/idx".to_owned())), ("LC_ALL".to_owned(), None)]);
    let result = runner.run(GitRunInput { env, ..input(&["env"]) }).await.unwrap();
    let env = rt::json::parse(&result.stdout).unwrap();

    assert_eq!(env.get("ORQ_CHECKPOINT_CANARY"), None, "process.env is never spread in");
    assert_eq!(env["HOME"], "/tmp/home");
    assert_eq!(env["GIT_INDEX_FILE"], "/tmp/idx");
    assert_eq!(env["GIT_TERMINAL_PROMPT"], "0", "a credential prompt can never park a child");
    assert_eq!(env.get("LC_ALL"), None, "an explicit undefined removes a key");
}

/// "a non-zero exit throws unless the caller allows it"
#[rt::test]
async fn a_non_zero_exit_throws_unless_allowed() {
    let dir = fake_git().await;
    let runner = runner_for(&dir, &[]);

    let (error, message) = exit_error(runner.run(input(&["exit", "3", "boom"])).await);
    assert_eq!(error.exit_code, 3);
    assert!(message.contains("boom"), "{message}");
    assert!(!error.retryable);

    let allowed = runner.run(GitRunInput { allow_non_zero_exit: true, ..input(&["exit", "3", "boom"]) }).await.unwrap();
    assert_eq!(allowed.exit_code, 3);
    assert!(allowed.stderr.contains("boom"));
}

/// "a git ended by a signal is a failure even when a non-zero exit is allowed"
#[rt::test]
async fn a_git_ended_by_a_signal_is_a_failure() {
    let dir = fake_git().await;
    exit_error(runner_for(&dir, &[]).run(GitRunInput { allow_non_zero_exit: true, ..input(&["signal"]) }).await);
}

/// "a hung child is killed at the deadline"
#[rt::test]
async fn a_hung_child_is_killed_at_the_deadline() {
    let dir = fake_git().await;
    let error = runner_for(&dir, &[]).run(GitRunInput { timeout_ms: Some(120), ..input(&["hang"]) }).await.unwrap_err();
    assert!(error.is::<GitTimeoutError>(), "{error}");
}

/// "output over the cap truncates, or fails when the answer must be whole"
#[rt::test]
async fn output_over_the_cap_truncates_or_fails() {
    let dir = fake_git().await;
    let runner = runner_for(&dir, &[]);
    let capped = || GitRunInput { max_output_bytes: Some(100), ..input(&["spew", "5000"]) };

    let truncated = runner.run(GitRunInput { append_truncation_marker: true, ..capped() }).await.unwrap();
    assert!(truncated.stdout_truncated);
    assert_eq!(truncated.stdout[..100], "x".repeat(100));
    assert!(truncated.stdout.ends_with("[truncated]"));

    let error = runner.run(GitRunInput { output_mode: Some(GitOutputMode::Error), ..capped() }).await.unwrap_err();
    assert!(error.is::<GitOutputLimitError>(), "{error}");
}

/// "a transient lock failure is retried, and only when the caller asked"
#[rt::test]
async fn a_transient_lock_failure_is_retried_only_when_asked() {
    let dir = fake_git().await;
    let runner = runner_for(&dir, &[]);

    let counter = dir.join("attempts-retry");
    let recovered = runner.run(GitRunInput { retry_transient: true, ..input(&["flaky", &counter, "2"]) }).await.unwrap();
    assert_eq!(recovered.stdout, "recovered after 3");

    let other = dir.join("attempts-plain");
    let (error, _) = exit_error(runner.run(input(&["flaky", &other, "2"])).await);
    assert!(error.retryable, "classified as transient, just not retried here");

    // Three attempts is the ceiling: a failure that outlasts them still surfaces.
    let stubborn = dir.join("attempts-stubborn");
    exit_error(runner.run(GitRunInput { retry_transient: true, ..input(&["flaky", &stubborn, "99"]) }).await);
}

/// "stdin reaches the child byte for byte"
#[rt::test]
async fn stdin_reaches_the_child_byte_for_byte() {
    let dir = fake_git().await;
    let payload = "delete refs/x\0\0delete refs/y\0\0";
    let result = runner_for(&dir, &[]).run(GitRunInput { stdin: Some(payload.to_owned()), ..input(&["stdin"]) }).await.unwrap();
    assert_eq!(result.stdout, payload.bytes().map(|byte| format!("{byte:02x}")).collect::<String>());
}

/// "a streaming scanner is never replayed by the retry"
///
/// Same flaky command as above, but with a stateful consumer attached: the retry must be off STRUCTURALLY, not by the caller remembering.
#[rt::test]
async fn a_streaming_scanner_is_never_replayed_by_the_retry() {
    let dir = fake_git().await;
    let counter = dir.join("attempts-scanner");
    let chunks: Rc<RefCell<Vec<u8>>> = Rc::default();
    let seen = chunks.clone();

    let scan = GitRunInput {
        retry_transient: true,
        on_stdout_chunk: Some(Rc::new(move |chunk| seen.borrow_mut().extend_from_slice(chunk))),
        ..input(&["flaky-stream", &counter, "2"])
    };
    exit_error(runner_for(&dir, &[]).run(scan).await);
    assert_eq!(fs::read_file_to_string(&counter).await.unwrap().trim(), "1", "the command ran exactly once");
    assert_eq!(*chunks.borrow(), b"record\0", "the scanner receives one real record, never a replay");
}

/// "an already-aborted signal never spawns a process"
#[rt::test]
async fn an_already_aborted_signal_never_spawns() {
    let dir = fake_git().await;
    let trace = dir.join("aborted-trace.log");
    let controller = AbortController::new();
    controller.abort();

    let error = runner_for(&dir, &[]).run(GitRunInput { signal: Some(controller.signal()), ..input(&["trace", &trace]) }).await.unwrap_err();
    assert!(error.is::<GitAbortedError>(), "{error}");
    assert_eq!(fs::read_file_to_string(&trace).await.unwrap_err().code(), Some("ENOENT"), "nothing ever ran");
}

/// "an abort mid-run kills the child and reports the abort"
#[rt::test]
async fn an_abort_mid_run_kills_the_child() {
    let dir = fake_git().await;
    let controller = AbortController::new();
    let started: Deferred<()> = Deferred::new();
    let ready = started.clone();
    let runner = runner_for(&dir, &[]);
    let hang = GitRunInput {
        timeout_ms: Some(30_000),
        allow_non_zero_exit: true,
        signal: Some(controller.signal()),
        on_stdout_chunk: Some(Rc::new(move |_| {
            ready.resolve(());
        })),
        ..input(&["hang"])
    };
    let pending = rt::spawn(async move { runner.run(hang).await });
    started.promise().await;
    controller.abort();
    let error = pending.await.unwrap_err();
    assert!(error.is::<GitAbortedError>(), "{error}");
}

/// "only real lock/ENOENT noise is classified as transient"
#[rt::test]
async fn only_lock_or_enoent_noise_is_transient() {
    let dir = fake_git().await;
    let runner = runner_for(&dir, &[]);
    for (stderr, retryable) in [
        ("fatal: Unable to create '/r/.git/index.lock': File exists.", true),
        ("error: open(\"a.txt\"): No such file or directory", true),
        ("error: pathspec 'nope' did not match any file", false),
    ] {
        assert_eq!(exit_error(runner.run(input(&["exit", "1", stderr])).await).0.retryable, retryable, "{stderr}");
    }
}

/// Not in the TS suite: a git that cannot start settles, with Node's own reason.
#[rt::test]
async fn a_git_that_cannot_start_says_why() {
    let dir = temp_dir("orq-nogit-");
    let git_env = Env::from([("PATH".to_owned(), dir.path().to_owned())]);
    let runner = create_git_runner(GitRunnerOptions { git_env, ..Default::default() });
    let error = runner.run(input(&["env"])).await.unwrap_err();
    assert!(GitError::is(&error));
    assert_eq!((error.name(), error.message()), ("GitSpawnError", "git failed to start (test): spawn git ENOENT"));
}
