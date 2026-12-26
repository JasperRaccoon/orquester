//! Port of apps/daemon/src/agent-host/adapters/claude/history-worker.mjs
//!
//! Claude adapter: the native-history worker (spec §4.5 "Rollback").
//!
//! The SDK's history helpers (`get_session_messages`, `fork_session`) read the process env for `CLAUDE_CONFIG_DIR`. The agent host serves
//! several accounts at once, so changing its own environment to read one thread's history would move every other thread's too. This is
//! therefore run as a **child process** with that one account's env.
//!
//! Usage: `<orquester-daemon> claude-history-worker <method> <sessionId> <jsonArgs>`. The `forkAtTurn` method also reads its boundary pairs as
//! JSON on stdin. Prints the JSON result on stdout. Failures exit non-zero with a message on stderr.

/// The `orquester-daemon` subcommand that runs [`run_claude_history_worker`].
pub const CLAUDE_HISTORY_WORKER_COMMAND: &str = "claude-history-worker";

/// The worker's `main`. `args` are those after the subcommand: `<getSessionMessages|forkSession|forkAtTurn> <sessionId> [json]`. Resolves to
/// the exit code once its output is flushed.
pub async fn run_claude_history_worker(args: &[String]) -> i32 {
    todo!()
}
