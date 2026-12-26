//! The real runner: the TypeScript suite drives pairing with a fake one only.
use super::*;

async fn sh(script: &str, options: SshRunOptions) -> SshRunResult {
    spawn_ssh_runner()("sh".into(), vec!["-c".into(), script.into()], options).await.unwrap()
}

#[rt::test]
async fn a_run_reads_its_input_in_the_c_locale_and_keeps_both_streams() {
    let options = SshRunOptions { input: Some("secret\n".into()), timeout_ms: 60_000 };
    let result = sh("cat; printf %s \"$LC_ALL\" >&2; exit 255", options).await;
    assert_eq!(result, SshRunResult { code: Some(255), stdout: "secret\n".into(), stderr: "C".into(), ..Default::default() });
}

#[rt::test]
async fn a_run_that_never_reads_its_input_still_ends() {
    let options = SshRunOptions { input: Some("x".repeat(1024 * 1024)), timeout_ms: 60_000 };
    assert_eq!(sh("exit 3", options).await, SshRunResult { code: Some(3), ..Default::default() });
}

#[rt::test]
async fn only_the_tail_of_a_long_output_is_kept() {
    let result = sh("head -c 300000 /dev/zero | tr '\\0' a; printf END", SshRunOptions { input: None, timeout_ms: 60_000 }).await;
    assert_eq!(result.stdout.len(), MAX_OUTPUT_CHARS);
    assert!(result.stdout.ends_with("aEND"));
}

#[rt::test]
async fn a_run_past_its_deadline_is_killed_and_a_missing_binary_is_named() {
    let late = sh("exec sleep 600", SshRunOptions { input: None, timeout_ms: 50 }).await;
    assert_eq!(late, SshRunResult { timed_out: true, ..Default::default() });

    let missing = spawn_ssh_runner()("/nonexistent/ssh".into(), vec![], SshRunOptions { input: None, timeout_ms: 60_000 }).await.unwrap();
    assert_eq!(missing, SshRunResult { spawn_error: Some("ENOENT".into()), ..Default::default() });
}
