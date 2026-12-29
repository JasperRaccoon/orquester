//! orq-agent-host-orchestration-1: port of 17 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/agent-host/`: the leaves the box launch, the checkpoints and the orchestrator are built on.
pub mod agent_host {
    pub mod boxes {
        pub mod box_tools;
        pub mod errors;
        pub mod launch_info;
        pub mod mcp_bridge_registry;
        pub mod mcp_plan;
        pub mod remote_child;
    }
    pub mod checkpoints {
        pub mod box_git;
        pub mod git;
    }
    pub mod ingestion {
        pub mod text_boundary;
    }
    pub mod orchestration {
        pub mod continuation_prompt;
        pub mod errors;
        pub mod fork;
        pub mod launch_config;
        pub mod launch_profile;
        pub mod pending_wake;
        pub mod validate;
    }
}
pub mod registry_pkg;
