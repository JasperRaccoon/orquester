//! orq-adapter-claude-1: port of 5 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/agent-host/`. The rest of the Claude adapter is in `orq-adapter-claude-2` … `-6`.
pub mod agent_host {
    pub mod adapters {
        pub mod claude {
            pub mod classify;
            pub mod local_process;
            pub mod skill_dispatch;
            pub mod skills;
            pub mod usage;
        }
    }
}
