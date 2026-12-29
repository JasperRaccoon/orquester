//! orq-agent-profile-2: port of 3 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/agent-profile/`: the service, its REST routes and the daemon-pointing MCP detector. The adapters, `infra/`,
/// `convert`, `import` and `preview_reads` are in the other `orq-agent-profile-*` crates.
pub mod agent_profile {
    pub mod daemon_mcp;
    pub mod routes;
    pub mod service;
}
