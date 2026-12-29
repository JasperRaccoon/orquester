//! orq-agent-host-support-2: port of 8 TypeScript modules (see plan/PORTMAP.tsv).
/// `src/agent-host/`. The rest of `support/` is in `orq-agent-host-support-1` and `orq-agent-host-session-tools-1`.
pub mod agent_host {
    pub mod support {
        pub mod deadline;
        pub mod env;
        pub mod leftover_processes;
        pub mod leftover_processes_testing;
        pub mod leftover_work;
        pub mod minimum_version;
        pub mod provider_leftovers;
        pub mod workspace_snapshots;
    }
}
