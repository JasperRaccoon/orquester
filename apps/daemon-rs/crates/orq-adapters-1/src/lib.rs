//! orq-adapters-1: port of 5 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/agent-host/adapters/`: what every provider adapter shares. The adapter table and each provider are in their own crates.
pub mod agent_host {
    pub mod adapters {
        pub mod attachment_lines;
        pub mod event_queue;
        pub mod mcp_app_capture;
        pub mod pending;
        pub mod profile_manifest;
    }
}
