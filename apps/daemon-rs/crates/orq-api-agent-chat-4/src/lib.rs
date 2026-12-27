//! orq-api-agent-chat-4: port of 6 TypeScript modules (see plan/PORTMAP.tsv).
pub mod api_pkg {
    pub mod agent_chat {
        pub mod compaction;
        pub mod failure_reason;
        pub mod interaction_mode;
        pub mod lineage;
        pub mod re_emitted;
        pub mod thread;
    }
}
