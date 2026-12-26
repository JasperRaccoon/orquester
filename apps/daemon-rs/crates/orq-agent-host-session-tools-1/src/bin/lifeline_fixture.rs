//! The process `lifeline_test.rs` kills: see `agent_host::support::lifeline_fixture`.
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    orq_agent_host_session_tools_1::agent_host::support::lifeline_fixture::main(&args)
}
