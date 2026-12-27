//! orq-agent-host-orchestration-2: port of 4 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/agent-host/`: the envelope builder, the liveness registry, the turn watchdog and the seams the orchestrator is built on.
pub mod agent_host {
    pub mod orchestration {
        pub mod events;
        pub mod liveness;
        pub mod runtime_seams;
        pub mod turn_watchdog;
    }
}
