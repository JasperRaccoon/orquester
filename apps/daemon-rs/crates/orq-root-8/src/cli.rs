//! Port of apps/daemon/src/cli.ts
//!
//! The one binary: the daemon, and under a subcommand each process TS starts by running another module with node.
pub use orq_adapter_claude_4::agent_host::adapters::claude::history_worker::{CLAUDE_HISTORY_WORKER_COMMAND, run_claude_history_worker};
pub use orq_agent_chat_2::agent_chat::supervisor::AGENT_HOST_SUBCOMMAND;
pub use orq_agent_host_2::agent_host::main::run_agent_host;
pub use orq_boxes_lends_1::boxes::agent_ssh::ssh_proxy_helper::{SSH_PROXY_HELPER_COMMAND, run_ssh_proxy_helper};
pub use orq_root_3::speech::worker::{SPEECH_WORKER_COMMAND, run_speech_worker};
pub use orq_root_7::daemon_index::{RunningDaemon, StartDaemonOptions, parse_appdir, start_daemon};
use rt::process::{SIGINT, SIGTERM, on_signal};
use rt::promise::Deferred;
use rt::{Result, console, process, time};
use std::cell::Cell;
use std::future::Future;
use std::rc::Rc;

/// The daemon stops, as on SIGTERM, once its stdin ends: the desktop app holds the other end, so its daemon never outlives it.
pub const EXIT_WITH_STDIN: &str = "--exit-with-stdin";

/// On a thread of its own, from the start: while the daemon boots, SIGTERM ends the process at once.
fn exit_with_stdin() {
    std::thread::spawn(|| {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
        let _ = process::kill(process::pid(), SIGTERM);
    });
}

/// Not in TS: `deploy/build-daemon.sh` runs a built binary with it before a release may use it.
pub const SELF_CHECK_COMMAND: &str = "self-check";

/// Starts nothing and writes nothing: whether this binary finds the files it ships with and a node. One line on stdout, or why not on stderr.
fn self_check() -> i32 {
    let assets = rt::assets::root().join(".orquester-daemon-assets");
    if !assets.is_file() {
        console::error(&format!("self-check: {} is missing", assets.display()));
        return 1;
    }
    let version = process::node_version();
    if version.is_empty() {
        console::error(&format!("self-check: no node at {}", process::node_path()));
        return 1;
    }
    console::log(&format!("self-check: ok, assets {}, node {version} at {}", rt::assets::path(""), process::node_path()));
    0
}

/// The binary's entry. `args` are those after the program name: a subcommand and its arguments, else the daemon's own (`--appdir <dir>`).
/// Resolves to the code the process must exit with at once; the daemon's resolves on SIGINT or SIGTERM (0; a stop that hangs is cut off
/// after 3 s) or when it failed to start (1, the error on stderr).
pub async fn run_cli(args: &[String]) -> i32 {
    if let Some((command, rest)) = args.split_first() {
        match command.as_str() {
            AGENT_HOST_SUBCOMMAND => return run_agent_host(rest).await,
            CLAUDE_HISTORY_WORKER_COMMAND => return run_claude_history_worker(rest).await,
            SSH_PROXY_HELPER_COMMAND => return run_ssh_proxy_helper(rest).await,
            SPEECH_WORKER_COMMAND => return exit_code_of(run_speech_worker().await.map(|()| 0)),
            SELF_CHECK_COMMAND => return self_check(),
            _ => {}
        }
    }
    if args.iter().any(|arg| arg == EXIT_WITH_STDIN) {
        exit_with_stdin();
    }
    let appdir = parse_appdir(args);
    let started = async move { start_daemon(StartDaemonOptions { appdir, cwd: Some(process::cwd()?), env: Some(process::env()), ..Default::default() }).await };
    exit_code_of(run_daemon(started).await)
}

/// `main().catch(…)`.
fn exit_code_of(ended: Result<i32>) -> i32 {
    ended.unwrap_or_else(|error| {
        console::error(&format!("{error:?}"));
        1
    })
}

/// Until the daemon is up, a signal keeps its default action and ends the process.
async fn run_daemon(started: impl Future<Output = Result<RunningDaemon>>) -> Result<i32> {
    let daemon = started.await?;
    let exit: Deferred<i32> = Deferred::new();
    let shutdown = {
        let (exit, stopping) = (exit.clone(), Cell::new(false));
        Rc::new(move || {
            if stopping.replace(true) {
                return;
            }
            // Safety net: if a graceful stop stalls (e.g. a connection that refuses to drain), force-exit after a short grace period so systemd
            // never has to wait out TimeoutStopSec and SIGKILL us. The tmux server lives in its own process tree and survives regardless
            // (KillMode=process).
            let forced = exit.clone();
            let force = time::set_timeout(3000, move || {
                forced.resolve(0);
            })
            .unref();
            let (stop, exit) = (daemon.stop.clone(), exit.clone());
            rt::spawn(async move {
                // `finally`: a stop that failed exits 0 too.
                let _ = stop().await;
                force.clear();
                exit.resolve(0);
            })
            .detach();
        })
    };
    for signal in [SIGINT, SIGTERM] {
        let shutdown = shutdown.clone();
        on_signal(signal, move |_| shutdown())?;
    }
    Ok(exit.promise().await)
}

#[cfg(test)]
#[path = "cli_test.rs"]
mod cli_test;
