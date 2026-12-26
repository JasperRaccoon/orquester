//! orq-adapter-claude-5: port of 7 TypeScript modules (see plan/PORTMAP.tsv): the Claude session (one SDK query per thread), its queues, the
//! approval decisions, the settings files' env, the subagent stop marks and a box session's launch. The adapter itself (`index.ts`) is in
//! `orq-adapter-claude-6`.
/// `src/agent-host/`. The rest of the Claude adapter is in `orq-adapter-claude-1` … `-4` and `-6`.
pub mod agent_host {
    pub mod adapters {
        pub mod claude {
            pub mod async_queue;
            pub mod box_launch;
            pub mod decisions;
            pub mod prompt_queue;
            pub mod session;
            pub mod settings_env;
            pub mod stopped_subagents;
        }
    }
}
