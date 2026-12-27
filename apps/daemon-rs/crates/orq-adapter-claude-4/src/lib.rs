//! orq-adapter-claude-4: port of 7 TypeScript modules (see plan/PORTMAP.tsv) and of `history-worker.mjs`.
/// `src/agent-host/`. The rest of the Claude adapter is in `orq-adapter-claude-1` … `-3`, `-5` and `-6`.
pub mod agent_host {
    pub mod adapters {
        pub mod claude {
            pub mod config_dir;
            pub mod deps;
            pub mod fork;
            pub mod goal_transcript;
            pub mod history;
            pub mod history_worker;
            pub mod probe;
            pub mod rollback;
        }
    }
}
