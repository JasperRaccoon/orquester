//! orq-agent-host-session-tools-1: port of 6 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/agent-host/`. The rest of `session-tools/` is in `orq-agent-host-session-tools-2` and `orq-agent-host-2`.
pub mod agent_host {
    pub mod session_tools {
        pub mod credentials;
        pub mod endpoint;
        pub mod legacy_definitions;
        pub mod mcp_server;
    }
    pub mod support {
        pub mod lifeline_fixture;
        pub mod spawn;
    }
}
