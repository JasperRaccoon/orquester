//! The built binary: each subcommand reaches its own process entry, anything else is the daemon. Every child here fails before it serves
//! anything, in a temp home and appdir.
use rt::process::{SIGKILL, SIGPIPE, SIGTERM, SIGUSR1, SIGXFSZ, SpawnOptions, SpawnSyncOptions, SpawnSyncReturns, Stdio, spawn, spawn_sync};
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

/// what `deploy/build-daemon.sh` asks a new binary: it names the files and the node it found, and starts and writes nothing
#[test]
fn self_check_names_what_it_found_and_starts_nothing() {
    let home = temp_dir("orq-cli-");
    let ended = run(&home, &["self-check"], vec![Stdio::Ignore, Stdio::Pipe, Stdio::Pipe]);
    assert_eq!(ended.status, Some(0), "{ended:?}");
    let told = ended.stdout_text();
    let assets = told.strip_prefix("self-check: ok, assets ").and_then(|rest| rest.split_once(", node v")).expect(&told).0;
    let shipped = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets");
    assert_eq!(std::fs::canonicalize(assets).unwrap(), std::fs::canonicalize(shipped).unwrap());
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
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

/// `--exit-with-stdin`: the daemon of a desktop app that is gone ends by itself (here before it is up, so by the signal)
#[test]
fn the_daemon_ends_with_its_stdin() {
    let home = temp_dir("orq-cli-");
    let env = [("PATH", "/usr/bin:/bin".to_owned()), ("HOME", home.path().to_owned()), ("ORQUESTER_HTTP_ENABLED", "false".to_owned())];
    let options = SpawnSyncOptions {
        cwd: Some(home.path().to_owned()),
        env: Some(env.map(|(name, value)| (name.to_owned(), value)).into_iter().collect()),
        stdio: vec![Stdio::Ignore, Stdio::Pipe, Stdio::Pipe].into(),
        timeout: 60_000,
        kill_signal: Some(SIGKILL),
        ..Default::default()
    };
    let appdir = home.join("appdir");
    let ended = spawn_sync(env!("CARGO_BIN_EXE_orquester-daemon"), &["--appdir", &appdir, "--exit-with-stdin"], options).unwrap();
    assert!(ended.status == Some(0) || ended.signal == Some(SIGTERM), "{ended:?}");
}

/// as under node: a parent's low soft limit of open files (systemd's 1024) and its ignored signals do not reach the daemon
#[cfg(target_os = "linux")]
#[rt::test]
async fn the_process_starts_as_node_starts_one() {
    use rt::net::{ServerOptions, create_server};
    let home = temp_dir("orq-cli-");
    let reached = rt::promise::Deferred::<bool>::new();
    let connected = reached.clone();
    // The helper runs until its peer answers, so it can be looked at once it has connected.
    let server = create_server(ServerOptions::default(), move |_| {
        connected.resolve(true);
    });
    let socket = home.join("proxy.sock");
    server.listen(&socket).await.unwrap();
    let script = r#"trap "" HUP TERM; ulimit -Sn 256; exec "$0" "$@""#;
    let args = ["-c", script, env!("CARGO_BIN_EXE_orquester-daemon"), "ssh-proxy-helper", &socket, "alias"];
    let child = spawn("/bin/sh", &args, SpawnOptions { stdio: [Stdio::Pipe, Stdio::Pipe, Stdio::Pipe].into(), ..Default::default() }).unwrap();
    child.on_exit({
        let reached = reached.clone();
        move |_, _| {
            reached.resolve(false);
        }
    });
    assert!(reached.promise().await, "the helper ended before it connected");
    let proc = |file: &str| std::fs::read_to_string(format!("/proc/{}/{file}", child.pid.unwrap())).unwrap();
    let (limits, status) = (proc("limits"), proc("status"));
    child.kill(SIGKILL);
    let files = limits.lines().find_map(|line| line.strip_prefix("Max open files")).unwrap();
    let [soft, hard] = files.split_whitespace().take(2).collect::<Vec<_>>()[..] else { panic!("{files}") };
    assert_eq!(soft, hard);
    let ignored = status.lines().find_map(|line| line.strip_prefix("SigIgn:")).unwrap();
    // Node's own two, SIGPIPE and SIGXFSZ, and SIGUSR1, for which node has its debugger.
    let expected: u64 = [SIGPIPE, SIGXFSZ, SIGUSR1].iter().map(|signal| 1 << (signal.number() - 1)).sum();
    assert_eq!(u64::from_str_radix(ignored.trim(), 16).unwrap(), expected);
}
