//! orq-agent-host-1: port of 2 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/agent-host/`: the service seams the host's packages code against, and the requests an MCP App makes.
pub mod agent_host {
    pub mod mcp_apps;
    pub mod services;
}
