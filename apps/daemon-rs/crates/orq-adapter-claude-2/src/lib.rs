//! orq-adapter-claude-2: port of 8 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/agent-host/`. The rest of the Claude adapter is in `orq-adapter-claude-1` and `orq-adapter-claude-3` … `-6`.
pub mod agent_host {
    pub mod adapters {
        pub mod claude {
            pub mod goal;
            pub mod launch;
            pub mod models;
            pub mod profile_launch;
            pub mod questions;
            pub mod session_tools;
            pub mod workflow;
            pub mod workflow_history;
        }
    }
}
