//! The native-history worker as a binary of its own, for tests: the daemon's own binary runs it as its subcommand
//! `CLAUDE_HISTORY_WORKER_COMMAND`. Same argv: that word, then the worker's arguments.
use orq_adapter_claude_4::agent_host::adapters::claude::history_worker::run_claude_history_worker;

fn main() {
    let args: Vec<String> = std::env::args().skip(2).collect();
    let code = rt::runtime::run(run_claude_history_worker(&args));
    std::process::exit(code);
}
