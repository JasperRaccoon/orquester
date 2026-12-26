//! Port of apps/daemon/src/agent-profile/infra/cli-runner.test.ts
use super::{
    AgentCliEnvOptions, AgentCliRun, RedactCliOutputOptions, build_agent_cli_env, redact_cli_output, run_agent_cli, run_agent_cli_or_throw,
};
use indexmap::IndexMap;
use orq_agent_profile_infra_1::agent_profile::errors::AgentProfileError;
use orq_api_5::api_pkg::AgentProfileErrorCode;
use rt::fs::{self, WatchOptions};
use rt::json;
use rt::process::{SIGKILL, SIGTERM, exec_file};
use rt::promise::Deferred;
use rt::testing::{TempDir, temp_dir};
use rt::{Env, os, path};

/// A fake agent CLI: `#!/usr/bin/env node` plus a body, executable. It gets `process.argv.slice(2)` as `args`.
struct FakeCli {
    _dir: TempDir,
    root: String,
    bin: String,
}
async fn fake_cli(body: &str) -> FakeCli {
    let dir = temp_dir("orquester-profile-cli-");
    let root = fs::realpath(&dir).await.unwrap();
    let (source, bin) = (path::join(&[&root, "source"]), path::join(&[&root, "fake-agent"]));
    fs::write_file(&source, format!("#!/usr/bin/env node\nconst args = process.argv.slice(2);\n{body}\n")).await.unwrap();
    // Another process writes the executable: a child forked by a parallel test would briefly hold our own write descriptor (ETXTBSY).
    exec_file("install", &["-m", "755", &source, &bin], Default::default()).await.unwrap();
    FakeCli { _dir: dir, root, bin }
}
fn run(bin: &str, args: &[&str], timeout_ms: i64) -> AgentCliRun {
    AgentCliRun { bin: bin.to_owned(), args: args.iter().map(|arg| (*arg).to_owned()).collect(), timeout_ms, ..AgentCliRun::default() }
}
fn vars(pairs: &[(&str, &str)]) -> IndexMap<String, String> {
    pairs.iter().map(|(key, value)| ((*key).to_owned(), (*value).to_owned())).collect()
}

/// exit code, stdout and stderr come back; argv reaches the CLI verbatim with no shell
#[rt::test]
async fn exit_code_stdout_and_stderr_come_back_argv_reaches_the_cli_verbatim() {
    let cli = fake_cli(r#"process.stdout.write(JSON.stringify(args)); process.stderr.write("warn\n"); process.exit(Number(args[0]));"#).await;
    let tricky = ["3", "$(whoami)", "a b; rm -rf /", "'\"`"];
    let result = run_agent_cli(run(&cli.bin, &tricky, 10_000)).await.unwrap();
    assert_eq!(result.code, Some(3));
    assert_eq!(result.signal, None);
    assert!(!result.timed_out);
    assert_eq!(json::parse_as::<Vec<String>>(&result.stdout).unwrap(), tricky);
    assert_eq!(result.stderr, "warn\n");

    assert_eq!(run_agent_cli(run(&cli.bin, &["0"], 10_000)).await.unwrap().code, Some(0));
}

/// input is fed to stdin; without input stdin is empty
#[rt::test]
async fn input_is_fed_to_stdin_without_input_stdin_is_empty() {
    let cli = fake_cli(
        r#"let data = ""; process.stdin.on("data", (c) => (data += c)); process.stdin.on("end", () => process.stdout.write("[" + data + "]"));"#,
    )
    .await;
    let fed = AgentCliRun { input: Some("hello\n".to_owned()), ..run(&cli.bin, &[], 10_000) };
    assert_eq!(run_agent_cli(fed).await.unwrap().stdout, "[hello\n]");
    assert_eq!(run_agent_cli(run(&cli.bin, &[], 10_000)).await.unwrap().stdout, "[]");
}

/// the child's env is built explicitly: agent homes, ORQUESTER_* and NODE_OPTIONS never leak
#[rt::test]
async fn the_childs_env_is_built_explicitly() {
    // `rt::env` is this test thread's own.
    for (name, value) in [
        ("ORQUESTER_HTTP_PASSWORD", "hunter2-secret"),
        ("CLAUDE_CONFIG_DIR", "/somewhere/.claude-account"),
        ("CODEX_HOME", "/somewhere/.codex-account"),
        ("GROK_HOME", "/somewhere/.grok-account"),
        ("OPENCODE_CONFIG_DIR", "/somewhere/.opencode-account"),
        ("NODE_OPTIONS", "--no-warnings"),
        ("SOME_RANDOM_TOKEN", "abc"),
        ("HTTPS_PROXY", "http://proxy.local:3128"),
    ] {
        rt::env::set(name, value);
    }
    let cli = fake_cli("process.stdout.write(JSON.stringify(process.env));").await;
    let extra = Some(vars(&[("CODEX_HOME", "/var/lib/orquester/.codex")]));
    let result = run_agent_cli(AgentCliRun { env: extra, ..run(&cli.bin, &[], 10_000) }).await.unwrap();
    let env: Env = json::parse_as(&result.stdout).unwrap();
    let get = |name: &str| env.get(name).map(String::as_str);
    for key in ["ORQUESTER_HTTP_PASSWORD", "CLAUDE_CONFIG_DIR", "GROK_HOME", "OPENCODE_CONFIG_DIR", "NODE_OPTIONS", "SOME_RANDOM_TOKEN"] {
        assert_eq!(get(key), None, "{key}");
    }
    assert_eq!(get("CODEX_HOME"), Some("/var/lib/orquester/.codex"), "an explicit extra is passed");
    assert_eq!(get("HTTPS_PROXY"), Some("http://proxy.local:3128"));
    assert_eq!(get("HOME"), Some(rt::env::get("HOME").unwrap_or_else(os::homedir).as_str()));
    assert_eq!(get("TERM"), Some("dumb"));
    assert_eq!(get("NO_COLOR"), Some("1"));
    let dirs: Vec<&str> = get("PATH").unwrap().split(path::DELIMITER).collect();
    assert!(dirs.contains(&path::join(&[&os::homedir(), ".local", "bin"]).as_str()), "the session PATH");
    assert!(dirs.contains(&cli.root.as_str()), "the bin's own dir");
}

/// buildAgentCliEnv refuses ORQUESTER_* and malformed extras
#[test]
fn build_agent_cli_env_refuses_orquester_names_and_malformed_extras() {
    for (name, value) in [("ORQUESTER_TOKEN", "x"), ("BAD NAME", "x"), ("OK", "a\0b")] {
        let extra = vars(&[(name, value)]);
        let error = build_agent_cli_env(AgentCliEnvOptions { bin: None, extra: Some(&extra) }, None).unwrap_err();
        assert!(error.is::<AgentProfileError>(), "{name}");
    }
    let process_env = vars(&[("HOME", "/home/test"), ("LANG", "de_DE.UTF-8"), ("ORQUESTER_X", "no"), ("PATH", "/usr/bin")]);
    let env = build_agent_cli_env(AgentCliEnvOptions::default(), Some(&process_env)).unwrap();
    assert_eq!(env["HOME"], "/home/test");
    assert_eq!(env["LANG"], "de_DE.UTF-8");
    assert!(!env.contains_key("ORQUESTER_X"));
}

/// a deadline kills the child and says so
#[rt::test]
async fn a_deadline_kills_the_child_and_says_so() {
    let cli = fake_cli("setInterval(() => {}, 1000);").await;
    // The clock stands still only for the tick: a real child ends in real time.
    tokio::time::pause();
    let pending = rt::spawn(run_agent_cli(run(&cli.bin, &[], 200)));
    rt::time::advance(200).await;
    tokio::time::resume();
    let result = pending.await.unwrap();
    assert!(result.timed_out);
    assert_eq!(result.code, None);
    assert_eq!(result.signal, Some(SIGTERM));
}

/// a child that ignores SIGTERM is SIGKILLed after the grace period
#[rt::test]
async fn a_child_that_ignores_sigterm_is_sigkilled_after_the_grace_period() {
    let cli = fake_cli(
        r#"process.on("SIGTERM", () => {}); require("node:fs").writeFileSync(args[0], "ready"); setInterval(() => {}, 1000);"#,
    )
    .await;
    let ready = Deferred::<()>::new();
    let seen = ready.clone();
    let watcher = fs::watch(&cli.root, WatchOptions::default(), move |_| {
        seen.resolve(());
    })
    .unwrap();
    let args = [path::join(&[&cli.root, "ready"])];
    let pending = rt::spawn(run_agent_cli(AgentCliRun { kill_grace_ms: Some(100), ..run(&cli.bin, &[&args[0]], 30_000) }));
    // SIGTERM is ignored before the deadline can fire, even on a loaded host.
    let started = rt::time::timeout(10_000, ready.promise()).await;
    watcher.close();
    tokio::time::pause();
    rt::time::advance(30_000).await;
    rt::time::advance(100).await;
    tokio::time::resume();
    let result = pending.await.unwrap();
    assert!(started.is_some(), "the child never got ready");
    assert!(result.timed_out);
    assert_eq!(result.signal, Some(SIGKILL));
}

/// output is capped per stream with a marker, and the child is still drained to its exit
#[rt::test]
async fn output_is_capped_per_stream_with_a_marker_and_the_child_is_still_drained() {
    let cli = fake_cli(r#"process.stdout.write("x".repeat(4 * 1024 * 1024 + 1)); process.stderr.write("y".repeat(50)); process.exitCode = 0;"#).await;
    let result = run_agent_cli(run(&cli.bin, &[], 10_000)).await.unwrap();
    assert_eq!(result.code, Some(0));
    let kept = result.stdout.strip_suffix("\n[output truncated at 4194304 bytes]").expect("the marker");
    assert_eq!(kept.len(), 4 * 1024 * 1024);
    assert!(kept.bytes().all(|byte| byte == b'x'));
    assert_eq!(result.stderr, "y".repeat(50));
}

/// runAgentCli rejects when the binary cannot be started
#[rt::test]
async fn run_agent_cli_rejects_when_the_binary_cannot_be_started() {
    let error = run_agent_cli(run("/nonexistent/agent-cli", &[], 1000)).await.unwrap_err();
    assert_eq!(error.code(), Some("ENOENT"));
}

/// runAgentCliOrThrow answers on success and throws AGENT_CLI_FAILED with redacted stderr
#[rt::test]
async fn run_agent_cli_or_throw_answers_on_success_and_fails_with_redacted_stderr() {
    let cli = fake_cli(
        r#"if (args[0] === "ok") { process.stdout.write("done"); process.exit(0); }
     process.stderr.write([
       "Authorization: Bearer abcdefghijklmnop",
       "key sk-ant-abcdefghijklmnopqrstuvwxyz",
       "clone https://user:pa55word@example.com/repo.git",
       "API_KEY=supersecretvalue",
       "in " + require("node:os").homedir() + "/.claude/settings.json",
       "\u001b[31mred\u001b[0m"
     ].join("\n"));
     process.exit(2);"#,
    )
    .await;
    assert_eq!(run_agent_cli_or_throw(run(&cli.bin, &["ok"], 10_000)).await.unwrap().stdout, "done");

    let error = run_agent_cli_or_throw(run(&cli.bin, &["plugin", "install", "x"], 10_000)).await.unwrap_err();
    let error = error.downcast_ref::<AgentProfileError>().expect("an AgentProfileError");
    assert_eq!(error.status, 502);
    assert_eq!(error.code, AgentProfileErrorCode::AgentCliFailed);
    let home = format!("{}/", os::homedir());
    for secret in ["abcdefghijklmnop", "sk-ant-", "pa55word", "supersecretvalue", &home, "\u{1b}"] {
        assert!(!error.message.contains(secret), "leaked {secret:?}: {}", error.message);
    }
    assert!(error.message.contains("~/.claude/settings.json"), "{}", error.message);
    assert!(error.message.contains("red"));
}

/// redactCliOutput masks credential shapes and named secrets but keeps ordinary text
#[test]
fn redact_cli_output_masks_credential_shapes_and_named_secrets_but_keeps_ordinary_text() {
    let options = RedactCliOutputOptions { home_dirs: Some(vec![]), literals: vec!["literal-secret-value".to_owned()] };
    let text = [
        "x-api-key: abc123",
        "\"client_secret\": \"s3cr3t-value\"",
        "password=hunter2",
        "ghp_abcdefghijklmnopqrstuvwxyz0123",
        "Installed plugin superpowers@claude-plugins-official (3 skills)",
    ];
    let out = redact_cli_output(&text.join("\n"), &options);
    for secret in ["abc123", "s3cr3t-value", "hunter2", "ghp_abcdefghijklmnopqrstuvwxyz0123"] {
        assert!(!out.contains(secret), "{secret}: {out}");
    }
    assert!(out.contains("Installed plugin superpowers@claude-plugins-official (3 skills)"));
    assert_eq!(redact_cli_output("value literal-secret-value here", &options), "value [redacted] here");
}
