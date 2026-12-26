//! orq-api-agent-chat-3: port of 3 TypeScript modules (see plan/PORTMAP.tsv).
pub mod api_pkg {
    pub mod agent_chat {
        pub mod adapter_types;
        #[cfg(test)]
        mod goal_test;
        pub mod model_selection;
        pub mod scheduled_prompts;
    }
}
