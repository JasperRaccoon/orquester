//! orq-adapter-claude-3: port of 3 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/agent-host/`. The rest of the Claude adapter is in `orq-adapter-claude-1`, `-2` and `-4` … `-6`.
pub mod agent_host {
    pub mod adapters {
        pub mod claude {
            pub mod cursor;
            pub mod fixtures;
            pub mod normalize;
        }
    }
}
