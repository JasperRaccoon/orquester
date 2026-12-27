//! The host process `two_hosts_test.rs` (orq-agent-host-support-1) starts: see `agent_host::two_hosts_fixture`.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    orq_agent_host_2::agent_host::two_hosts_fixture::main(&args)
}
