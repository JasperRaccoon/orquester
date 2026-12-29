//! orq-agent-host-boxes-1: port of 7 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/agent-host/`: the adapter interface, and agent CLIs in boxes. The leaves of `boxes/` (errors, launch info, box tools, the
/// remote child, the MCP plan and registry) are in `orq-agent-host-orchestration-1`.
pub mod agent_host {
    pub mod adapter;
    pub mod adapter_testing;
    pub mod boxes;
}
