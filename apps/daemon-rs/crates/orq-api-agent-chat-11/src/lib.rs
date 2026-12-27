//! orq-api-agent-chat-11: port of 4 TypeScript modules (see plan/PORTMAP.tsv).
pub mod api_pkg {
    pub mod agent_chat {
        pub mod delegation;
        pub mod idle_compaction;
        pub mod usage_limit;
        pub mod wire;

        // Tests of modules in lower crates, which `plan/units.json` gives to this one: they need several of those crates.
        #[cfg(test)]
        mod secret_requests_test;
        #[cfg(test)]
        mod thread_tools_test;
        #[cfg(test)]
        mod tool_approvals_test;
    }
}
