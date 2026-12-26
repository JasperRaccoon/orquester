//! The built binary: each subcommand reaches its own process entry, anything else is the daemon. Every child here fails before it serves
//! anything, in a temp home and appdir.
use rt::process::{SIGKILL, SpawnSyncOptions, SpawnSyncReturns, Stdio, spawn_sync};
use rt::testing::{TempDir, temp_dir};

fn run(home: &TempDir, args: &[&str], stdio: Vec<Stdio>) -> SpawnSyncReturns {
    let env = [("PATH", "/usr/bin:/bin"), ("HOME", home.path())].map(|(name, value)| (name.to_owned(), value.to_owned()));
    let options = SpawnSyncOptions {
        cwd: Some(home.path().to_owned()),
        env: Some(env.into_iter().collect()),
        stdio: stdio.into(),
        timeout: 60_000,
        kill_signal: Some(SIGKILL),
        ..Default::default()
    };
    spawn_sync(env!("CARGO_BIN_EXE_orquester-daemon"), args, options).unwrap()
}

/// each subcommand is its own process, with its own arguments and exit code
#[test]
fn each_subcommand_is_its_own_process() {
    let home = temp_dir("orq-cli-");
    let file = home.write("a-file", "");
    let appdir = format!("{file}/appdir");
    let cases: [(&[&str], i64, &str); 5] = [
        (&["ssh-proxy-helper"], 255, "orq: usage: ssh-proxy-helper.mjs <socket> <alias> [<chat id>]\n"),
        (&["ssh-proxy-helper", "/nowhere", ""], 255, ": usage: ssh-proxy-helper.mjs <socket> <alias> [<chat id>]\n"),
        (&["claude-history-worker"], 1, "usage: history-worker <getSessionMessages|forkSession|forkAtTurn> <sessionId> [json]"),
        (&["claude-history-worker", "nope", "s"], 1, "unknown history method 'nope'"),
        (&["agent-host", "--appdir", &appdir], 1, "[agent-host] failed to start Error: ENOTDIR: not a directory, mkdir "),
    ];
    for (args, status, stderr) in cases {
        let ended = run(&home, args, vec![Stdio::Ignore, Stdio::Pipe, Stdio::Pipe]);
        assert_eq!(ended.status, Some(status), "{args:?}: {ended:?}");
        assert!(ended.stderr_text().starts_with(stderr), "{args:?}: {ended:?}");
        assert_eq!(ended.stdout_text(), "", "{args:?}");
    }
}

/// the speech worker needs its pipe on descriptor 3: without it, the failure is on stderr and the code is 1
#[test]
fn a_speech_worker_without_its_pipe_exits_1() {
    let home = temp_dir("orq-cli-");
    let ended = run(&home, &["speech-worker"], vec![Stdio::Ignore, Stdio::Pipe, Stdio::Pipe]);
    assert_eq!(ended.status, Some(1), "{ended:?}");
    assert_ne!(ended.stderr_text(), "");
}

/// `main().catch(…)`: a daemon that cannot start says why on stderr and exits 1, whichever way its appdir was given
#[test]
fn a_daemon_that_cannot_start_exits_1() {
    let home = temp_dir("orq-cli-");
    home.write("appdir/daemon/daemon.json", "{");
    let appdir = home.join("appdir");
    for args in [vec!["--appdir".to_owned(), appdir.clone()], vec![format!("--appdir={appdir}")], vec!["ignored".to_owned(), "--appdir".to_owned(), "appdir".to_owned()]] {
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let ended = run(&home, &args, vec![Stdio::Ignore, Stdio::Pipe, Stdio::Pipe]);
        assert_eq!(ended.status, Some(1), "{args:?}: {ended:?}");
        assert!(ended.stderr_text().contains("daemon.json is unreadable ("), "{args:?}: {ended:?}");
        assert!(ended.stderr_text().contains(&format!("{appdir}/daemon/")), "{args:?}: {ended:?}");
    }
}
