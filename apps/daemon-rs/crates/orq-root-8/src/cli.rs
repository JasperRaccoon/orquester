//! Port of apps/daemon/src/cli.ts
//!
//! The one binary: the daemon, and under a subcommand each process TS starts by running another module with node.
pub use orq_adapter_claude_4::agent_host::adapters::claude::history_worker::{CLAUDE_HISTORY_WORKER_COMMAND, run_claude_history_worker};
pub use orq_agent_chat_2::agent_chat::supervisor::AGENT_HOST_SUBCOMMAND;
pub use orq_agent_host_2::agent_host::main::run_agent_host;
pub use orq_boxes_lends_1::boxes::agent_ssh::ssh_proxy_helper::{SSH_PROXY_HELPER_COMMAND, run_ssh_proxy_helper};
pub use orq_root_3::speech::worker::{SPEECH_WORKER_COMMAND, run_speech_worker};
pub use orq_root_7::daemon_index::{parse_appdir, start_daemon};

/// The binary's entry. `args` are those after the program name: a subcommand and its arguments, else the daemon's own (`--appdir <dir>`).
/// Resolves to the code the process must exit with at once; the daemon's resolves on SIGINT or SIGTERM (0; a stop that hangs is cut off
/// after 3 s) or when it failed to start (1, the error on stderr).
pub async fn run_cli(_args: &[String]) -> i32 {
    todo!()
}
