//! orq-agent-host-orchestration-3: port of 6 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/agent-host/orchestration/`: what the orchestrator decides by (restart, continuation, slash commands, the snapshot's window), the
/// chunked fold and the provider snapshot registry.
pub mod agent_host {
    pub mod orchestration {
        pub mod continuation_policy;
        pub mod fold_ops;
        pub mod provider_snapshots;
        pub mod session_policy;
        pub mod slash;
        pub mod wire_window;

        /// Commands' validation, the version gate and create-time resume are modules of `orq-agent-host-orchestration-1` and `orq-agent-host-store-1`;
        /// their TS test file also covers this crate's `slash`.
        #[cfg(test)]
        mod validate_test;
    }
}
