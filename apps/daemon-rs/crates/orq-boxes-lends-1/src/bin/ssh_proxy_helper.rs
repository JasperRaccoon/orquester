//! The ProxyCommand helper as a binary of its own, for tests: the daemon's own binary runs it as its subcommand
//! `SSH_PROXY_HELPER_COMMAND`. Same argv: that word, then the helper's arguments.
use orq_boxes_lends_1::boxes::agent_ssh::ssh_proxy_helper::run_ssh_proxy_helper;

fn main() {
    let args: Vec<String> = std::env::args().skip(2).collect();
    let code = rt::runtime::run(async move { run_ssh_proxy_helper(&args).await });
    std::process::exit(code);
}
