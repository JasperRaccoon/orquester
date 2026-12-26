//! orq-agent-profile-2: port of 4 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/agent-profile/`: the service, its REST routes, the agent homes and the daemon-pointing MCP detector. The adapters, `infra/`,
/// `convert`, `import` and `preview_reads` are in the other `orq-agent-profile-*` crates.
pub mod agent_profile {
    pub mod daemon_mcp;
    pub mod homes;
    pub mod routes;
    pub mod service;
}
